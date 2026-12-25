#![allow(
	clippy::panic_in_result_fn,
	clippy::arithmetic_side_effects,
	reason = "Independent analytic reference and bounded admission tests"
)]
use quest_cfd::{
	cases::physical_model::PhysicalModel,
	histories::classical_history::{ReferenceBudget, solve_reference},
	histories::history::HistorySystem,
	histories::temporal_layout::{TemporalGrid, TemporalOrder},
};
use quest_numerics::{Complex64, SparseFormat, SparseLimits, SparseMatrix};
use std::sync::Arc;
#[test]
fn complex_constant_history_is_recovered_and_budget_checked()
-> Result<(), Box<dyn std::error::Error>> {
	let zero =
		SparseMatrix::from_triplets(2, 2, SparseFormat::Csr, vec![], SparseLimits::default())?;
	let initial = [Complex64::new(1., -0.5), Complex64::new(-0.2, 2.)];
	for order in [TemporalOrder::Dg1, TemporalOrder::Dg2] {
		let history = HistorySystem::assemble(
			&zero,
			&initial,
			&TemporalGrid::new(0.1, 3, order)?,
			SparseLimits::default(),
		)?;
		let result = solve_reference(&history, ReferenceBudget::default())?;
		assert!(result.relative_residual < 1e-13);
		for (actual, expected) in result.solution.iter().zip(initial.iter().cycle()) {
			assert!((*actual - *expected).norm() < 1e-13);
		}
		assert!(
			solve_reference(
				&history,
				ReferenceBudget {
					max_bytes: 1,
					..ReferenceBudget::default()
				}
			)
			.is_err()
		);
		assert!(
			solve_reference(
				&history,
				ReferenceBudget {
					max_work: 1,
					..ReferenceBudget::default()
				}
			)
			.is_err()
		);
	}
	Ok(())
}

#[test]
fn burgers_history_refines_time_at_fixed_full_physical_and_lift_dimensions()
-> Result<(), Box<dyn std::error::Error>> {
	use quest_cfd::{
		cases::burgers::BurgersDg,
		lifting::carleman::{CarlemanLimits, SymmetricCarleman},
	};
	let model = BurgersDg::new(4, 1, 0.1)?;
	let initial = model.initial_state(0.01)?;
	let ode = model
		.polynomial_ode(quest_mathcore::multivariate::PolynomialLimits::default())?
		.ode;
	let scale = ode
		.experimental_scaling(&initial, 0.1)?
		.scale
		.ok_or("nonzero initial state")?;
	let hierarchy = SymmetricCarleman::new(Arc::clone(&ode), 2, scale, CarlemanLimits::default())?;
	assert_eq!(hierarchy.dimension(), 44);
	assert_eq!(hierarchy.physical_dimension(), 8);
	let reference = hierarchy.integrate_rk4(&initial, 0.000_025, 4000)?;
	let lifted: Vec<_> = hierarchy
		.lift(&initial)?
		.into_iter()
		.map(Complex64::from)
		.collect();
	for order in [1, 2] {
		let mut previous = f64::INFINITY;
		for slabs in [1, 2, 4] {
			let history = HistorySystem::assemble_dynamics(
				&hierarchy,
				&lifted,
				&TemporalGrid::new(0.1, slabs, TemporalOrder::try_from(order)?)?,
				SparseLimits::default(),
			)?;
			let result = solve_reference(
				&history,
				ReferenceBudget {
					max_dimension: 1024,
					max_work: 2_000_000_000,
					..ReferenceBudget::default()
				},
			)?;
			let error = history
				.layout()
				.final_node()
				.values(&result.solution)?
				.iter()
				.zip(&reference)
				.fold(0_f64, |norm, (a, b)| norm.hypot((a - b).norm()));
			eprintln!(
				"Burgers DG{order} slabs={slabs}, dimension={}, final full-hierarchy error={error:e}, residual={:e}",
				history.operator().rows(),
				result.relative_residual
			);
			assert!(
				error < previous / 2.,
				"temporal refinement did not improve {previous:e} -> {error:e}"
			);
			previous = error;
		}
	}
	Ok(())
}

#[test]
fn solve_reference_rejects_singular_and_nonfinite_inputs() -> Result<(), Box<dyn std::error::Error>>
{
	// Small rank-deficient DG1 history: det([[ -0.5i, 0.5 ], [ -0.5, -0.5i ]]) = 0.
	let singular_small = SparseMatrix::from_triplets(
		1,
		1,
		SparseFormat::Csr,
		vec![(0, 0, Complex64::new(1., 1.))],
		SparseLimits::default(),
	)?;
	let history_small = HistorySystem::assemble(
		&singular_small,
		&[Complex64::from(1.)],
		&TemporalGrid::new(1., 1, TemporalOrder::Dg1)?,
		SparseLimits::default(),
	)?;
	let err = solve_reference(&history_small, ReferenceBudget::default())
		.err()
		.ok_or("expected singular small history to reject")?;
	assert!(err.to_string().contains("singular"));

	// Rank-deficient history above faer's recursion_threshold (16): n = 20.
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
	let err = solve_reference(&history_large, ReferenceBudget::default())
		.err()
		.ok_or("expected singular large history to reject")?;
	assert!(err.to_string().contains("singular"));

	// Nonfinite generator, initial state, and tolerance are rejected cleanly.
	assert!(
		SparseMatrix::from_triplets(
			1,
			1,
			SparseFormat::Csr,
			vec![(0, 0, Complex64::new(f64::NAN, 0.))],
			SparseLimits::default(),
		)
		.is_err()
	);
	assert!(
		HistorySystem::assemble(
			&SparseMatrix::from_triplets(1, 1, SparseFormat::Csr, vec![], SparseLimits::default())?,
			&[Complex64::new(f64::INFINITY, 0.)],
			&TemporalGrid::new(0.1, 1, TemporalOrder::Dg1)?,
			SparseLimits::default(),
		)
		.is_err()
	);
	let valid = HistorySystem::assemble(
		&SparseMatrix::from_triplets(1, 1, SparseFormat::Csr, vec![], SparseLimits::default())?,
		&[Complex64::from(1.)],
		&TemporalGrid::new(0.1, 1, TemporalOrder::Dg1)?,
		SparseLimits::default(),
	)?;
	assert!(
		solve_reference(
			&valid,
			ReferenceBudget {
				relative_residual: f64::NAN,
				..ReferenceBudget::default()
			}
		)
		.is_err()
	);
	Ok(())
}

#[test]
fn solve_reference_enforces_exact_padded_byte_and_work_boundaries()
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
	let n = history.operator().rows();
	assert_eq!(n, 18);
	let full = solve_reference(&history, ReferenceBudget::default())?;
	assert!(full.relative_residual < 1e-13);

	// Padded (18, 18) + (18, 1) with 64-byte alignment (stride 20), perm/perm_inv, factor scratch.
	let min_lu_bytes = 20 * 18 * size_of::<Complex64>()
		+ 20 * size_of::<Complex64>()
		+ 2 * 18 * size_of::<usize>()
		+ 18 * size_of::<usize>();
	assert!(
		full.modeled_peak_bytes >= history.retained_bytes()? + min_lu_bytes,
		"modeled_peak_bytes {} did not cover retained {} + padded LU {min_lu_bytes}",
		full.modeled_peak_bytes,
		history.retained_bytes()?
	);

	let exact = solve_reference(
		&history,
		ReferenceBudget {
			max_bytes: full.modeled_peak_bytes,
			max_work: full.modeled_work,
			..ReferenceBudget::default()
		},
	)?;
	assert!(exact.relative_residual < 1e-13);
	assert!(
		solve_reference(
			&history,
			ReferenceBudget {
				max_bytes: full.modeled_peak_bytes - 1,
				max_work: full.modeled_work,
				..ReferenceBudget::default()
			},
		)
		.is_err()
	);
	assert!(
		solve_reference(
			&history,
			ReferenceBudget {
				max_bytes: full.modeled_peak_bytes,
				max_work: full.modeled_work - 1,
				..ReferenceBudget::default()
			},
		)
		.is_err()
	);
	Ok(())
}
