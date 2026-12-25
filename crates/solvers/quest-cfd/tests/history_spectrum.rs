#![allow(
	clippy::panic_in_result_fn,
	clippy::arithmetic_side_effects,
	reason = "Independent small spectral bounds and rejecting resource fixtures"
)]
use quest_cfd::{
	cases::physical_model::PhysicalModel,
	histories::history::HistorySystem,
	histories::history_spectrum::{ReferenceSpectrumBudget, reference_spectrum},
	histories::temporal_layout::{TemporalGrid, TemporalOrder},
};
use quest_numerics::{Complex64, SparseFormat, SparseLimits, SparseMatrix};

#[test]
fn interval_reference_certifies_complex_nonnormal_dg1_and_dg2()
-> Result<(), Box<dyn std::error::Error>> {
	let limits = SparseLimits::default();
	let g = SparseMatrix::from_triplets(
		2,
		2,
		SparseFormat::Csr,
		vec![
			(0, 0, Complex64::from(-1.)),
			(0, 1, Complex64::new(0., 30.)),
			(1, 1, Complex64::from(-2.)),
		],
		limits,
	)?;
	for order in [1, 2] {
		let h = HistorySystem::assemble(
			&g,
			&[Complex64::new(1., -0.3), Complex64::new(0.2, 0.8)],
			&TemporalGrid::new(0.1, 2, TemporalOrder::try_from(order)?)?,
			limits,
		)?;
		let (bound, report) = reference_spectrum(&h, ReferenceSpectrumBudget::default())?;
		assert!(bound.lower() > 0.01);
		assert!(bound.upper() > bound.lower());
		assert!(report.residual_norm_upper < 1e-11);
		assert_eq!(report.temporal_order, order);
		assert_eq!(report.history_dimension, 4 * (order + 1));
		assert!(format!("{:?}", bound.evidence()).contains("DenseReference"));
		for policy in [
			ReferenceSpectrumBudget {
				max_dimension: 1,
				..ReferenceSpectrumBudget::default()
			},
			ReferenceSpectrumBudget {
				max_bytes: 1,
				..ReferenceSpectrumBudget::default()
			},
			ReferenceSpectrumBudget {
				max_work: 1,
				..ReferenceSpectrumBudget::default()
			},
		] {
			assert!(reference_spectrum(&h, policy).is_err());
		}
	}
	Ok(())
}

#[test]
fn known_constant_singular_value_and_complete_burgers_window()
-> Result<(), Box<dyn std::error::Error>> {
	use quest_cfd::{
		cases::burgers::BurgersDg,
		lifting::carleman::{CarlemanLimits, SymmetricCarleman},
	};
	let zero =
		SparseMatrix::from_triplets(1, 1, SparseFormat::Csr, vec![], SparseLimits::default())?;
	let h = HistorySystem::assemble(
		&zero,
		&[Complex64::from(1.)],
		&TemporalGrid::new(0.1, 1, TemporalOrder::Dg1)?,
		SparseLimits::default(),
	)?;
	let (b, _) = reference_spectrum(&h, ReferenceSpectrumBudget::default())?;
	assert!(b.lower() <= std::f64::consts::FRAC_1_SQRT_2);
	assert!(b.upper() >= std::f64::consts::FRAC_1_SQRT_2);
	assert!(b.lower() > 0.49);
	let model = BurgersDg::new(4, 1, 0.1)?;
	let initial = model.initial_state(0.01)?;
	let ode = model
		.polynomial_ode(quest_mathcore::multivariate::PolynomialLimits::default())?
		.ode;
	let scale = ode
		.experimental_scaling(&initial, 0.1)?
		.scale
		.ok_or("scale")?;
	let lift = SymmetricCarleman::new(ode, 2, scale, CarlemanLimits::default())?;
	let z: Vec<_> = lift
		.lift(&initial)?
		.into_iter()
		.map(Complex64::from)
		.collect();
	let history = HistorySystem::assemble_dynamics(
		&lift,
		&z,
		&TemporalGrid::new(0.1, 2, TemporalOrder::Dg1)?,
		SparseLimits::default(),
	)?;
	assert!(history.spectral_bounds(SparseLimits::default()).is_err());
	let (bounds, report) = reference_spectrum(&history, ReferenceSpectrumBudget::default())?;
	assert_eq!(report.history_dimension, 176);
	assert!(bounds.lower() > 0.1);
	eprintln!(
		"full Burgers bound={}, upper={}, residual={}, work={}, bytes={}",
		bounds.lower(),
		bounds.upper(),
		report.residual_norm_upper,
		report.modeled_work,
		report.modeled_peak_bytes
	);
	// Independent direct-history reference for the executed native fixture;
	// this result never enters the inverse circuit or its spectral checker.
	let direct = quest_cfd::histories::classical_history::solve_reference(
		&history,
		quest_cfd::histories::classical_history::ReferenceBudget::default(),
	)?;
	let endpoint: Vec<_> = history
		.layout()
		.final_node()
		.values(&direct.solution)?
		.iter()
		.map(|z| z.re)
		.collect();
	let physical = lift.layout().coordinates(&endpoint, lift.scale())?;
	eprintln!(
		"BURGER_HISTORY_REFERENCE_JSON={}",
		serde_json::json!({
			"status":"independent bounded classical direct-history solve",
			"quantum_execution":false,"physical_coordinates":physical,
			"history_relative_residual":direct.relative_residual,
			"history_dimension":176,"physical_dimension":8,"carleman_order":2,
			"horizon":0.1,"temporal_order":1,"time_slabs":2,
			"physical_scale":lift.scale(),"spectral_certificate":report,
		})
	);
	Ok(())
}

#[test]
fn opt_in_spectral_evidence_executes_the_same_constant_inverse()
-> Result<(), Box<dyn std::error::Error>> {
	use quest_cfd::solve::{SolveBackend, SolveBudget, solve_history_with_reference_spectrum};
	let zero =
		SparseMatrix::from_triplets(1, 1, SparseFormat::Csr, vec![], SparseLimits::default())?;
	let h = HistorySystem::assemble(
		&zero,
		&[Complex64::new(0.3, 0.8)],
		&TemporalGrid::new(0.1, 1, TemporalOrder::Dg1)?,
		SparseLimits::default(),
	)?;
	let (result, report) = solve_history_with_reference_spectrum(
		&h,
		SolveBudget::default(),
		SolveBackend::ScalarReference,
		ReferenceSpectrumBudget::default(),
	)?;
	assert!(report.residual_norm_upper < 1e-12);
	assert!(result.relative_residual < 0.01);
	assert!(result.projector_response_bound.is_some());
	for z in result.solution {
		assert!((z - Complex64::new(0.3, 0.8)).norm() < 0.01);
	}
	Ok(())
}

#[test]
fn singular_stored_history_rejects_instead_of_certifying_a_pseudoinverse()
-> Result<(), Box<dyn std::error::Error>> {
	// DG1 B=[[.5-.5g,.5],[-.5,.5-.5g]], g=1+i, has determinant zero.
	let g = SparseMatrix::from_triplets(
		1,
		1,
		SparseFormat::Csr,
		vec![(0, 0, Complex64::new(1., 1.))],
		SparseLimits::default(),
	)?;
	let history = HistorySystem::assemble(
		&g,
		&[Complex64::from(1.)],
		&TemporalGrid::new(1., 1, TemporalOrder::Dg1)?,
		SparseLimits::default(),
	)?;
	assert!(reference_spectrum(&history, ReferenceSpectrumBudget::default()).is_err());

	// Also verify singular rank-deficient rejection above faer's recursion_threshold (16).
	let mut triplets = Vec::new();
	for i in 0..10 {
		triplets.push((i, i, Complex64::new(1., 1.)));
	}
	let singular_large =
		SparseMatrix::from_triplets(10, 10, SparseFormat::Csr, triplets, SparseLimits::default())?;
	let history_large = HistorySystem::assemble(
		&singular_large,
		&[Complex64::from(1.); 10],
		&TemporalGrid::new(1., 1, TemporalOrder::Dg1)?,
		SparseLimits::default(),
	)?;
	assert_eq!(history_large.operator().rows(), 20);
	let err = reference_spectrum(&history_large, ReferenceSpectrumBudget::default())
		.err()
		.ok_or("expected singular large history to reject")?;
	assert!(err.to_string().contains("singular"));
	Ok(())
}

#[test]
fn reference_spectrum_enforces_exact_padded_byte_and_work_boundaries()
-> Result<(), Box<dyn std::error::Error>> {
	// n = 18 crosses faer's recursion_threshold (16) and pads column stride 18 -> 20.
	let mut triplets = Vec::new();
	for i in 0..9 {
		triplets.push((i, i, Complex64::new(-1., 0.25)));
		if i + 1 < 9 {
			triplets.push((i, i + 1, Complex64::new(0., 0.5)));
		}
	}
	let g =
		SparseMatrix::from_triplets(9, 9, SparseFormat::Csr, triplets, SparseLimits::default())?;
	let history = HistorySystem::assemble(
		&g,
		&[Complex64::new(1., -0.5); 9],
		&TemporalGrid::new(0.1, 1, TemporalOrder::Dg1)?,
		SparseLimits::default(),
	)?;
	assert_eq!(history.operator().rows(), 18);
	let (bounds, full) = reference_spectrum(&history, ReferenceSpectrumBudget::default())?;
	assert!(bounds.lower() > 0.01);
	assert!(full.residual_norm_upper < 1e-12);

	// Three padded (18, 18) matrices (LU, output, inverse scratch) plus perm/perm_inv.
	let min_lu_bytes = 3 * 20 * 18 * size_of::<Complex64>() + 2 * 18 * size_of::<usize>();
	assert!(
		full.modeled_peak_bytes >= history.retained_bytes()? + min_lu_bytes,
		"modeled_peak_bytes {} did not cover retained {} + padded LU {min_lu_bytes}",
		full.modeled_peak_bytes,
		history.retained_bytes()?
	);

	let (_, exact) = reference_spectrum(
		&history,
		ReferenceSpectrumBudget {
			max_bytes: full.modeled_peak_bytes,
			max_work: full.modeled_work,
			..ReferenceSpectrumBudget::default()
		},
	)?;
	assert!(exact.residual_norm_upper < 1e-12);
	assert!(
		reference_spectrum(
			&history,
			ReferenceSpectrumBudget {
				max_bytes: full.modeled_peak_bytes - 1,
				max_work: full.modeled_work,
				..ReferenceSpectrumBudget::default()
			},
		)
		.is_err()
	);
	assert!(
		reference_spectrum(
			&history,
			ReferenceSpectrumBudget {
				max_bytes: full.modeled_peak_bytes,
				max_work: full.modeled_work - 1,
				..ReferenceSpectrumBudget::default()
			},
		)
		.is_err()
	);
	Ok(())
}
