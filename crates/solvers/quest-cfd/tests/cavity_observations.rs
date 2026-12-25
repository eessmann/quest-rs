#![allow(
	clippy::arithmetic_side_effects,
	clippy::indexing_slicing,
	clippy::panic_in_result_fn,
	reason = "Assertions on fixed independent reflected velocity fields test component parity and sampled statistics"
)]
use quest_cfd::{
	CfdError,
	cases::{CaseId, CaseObservables, CaseRequest, ReferenceRequest},
	readout::cavity_observations::cavity_3d_probes,
};

#[test]
fn reflection_uses_vector_parity_and_records_both_secondary_planes() -> Result<(), CfdError> {
	let result =
		cavity_3d_probes(|points| Ok(points.iter().map(|&[x, y, z]| [x, y, z - 0.5]).collect()))?;
	assert_eq!(result.sample_queries, 810);
	assert_eq!(result.reflection_pairs, 324);
	assert_eq!(result.x_midplane.len(), 81);
	assert_eq!(result.y_midplane.len(), 81);
	assert!(result.reflection_rms_defect < 1e-15);
	assert!(result.reflection_maximum_defect < 1e-15);
	assert!((result.sampled_spanwise_velocity_rms - (1_f64 / 15.).sqrt()).abs() < 1e-15);
	assert!(
		result
			.x_midplane
			.iter()
			.all(|p| p.point[0].to_bits() == 0.5_f64.to_bits())
	);
	assert!(
		result
			.y_midplane
			.iter()
			.all(|p| p.point[1].to_bits() == 0.5_f64.to_bits())
	);
	let broken = cavity_3d_probes(|points| Ok(vec![[0., 0., 2.]; points.len()]))?;
	assert!((broken.reflection_rms_defect - 4.).abs() < 1e-13);
	assert!((broken.reflection_maximum_defect - 4.).abs() < 1e-13);
	Ok(())
}

#[test]
fn malformed_and_nonfinite_samples_reject() {
	assert!(cavity_3d_probes(|_| Ok(Vec::new())).is_err());
	for value in [f64::NAN, f64::INFINITY, f64::MAX] {
		assert!(cavity_3d_probes(|points| Ok(vec![[value; 3]; points.len()])).is_err());
	}
}

#[test]
fn complete_cavity_references_expose_diagnostics_at_both_orders() -> Result<(), CfdError> {
	let observe = |id, order| -> Result<_, CfdError> {
		let reference = CaseRequest {
			order: Some(order),
			..CaseRequest::new(id)
		}
		.admit()?
		.assemble()?
		.reference(ReferenceRequest {
			dt: 0.0001,
			steps: 2,
			max_work: ReferenceRequest::DEFAULT_MAX_WORK,
		})?;
		match reference.observables {
			CaseObservables::Box(observables) => Ok(observables),
			_ => Err(CfdError::Assembly("a cavity is a box")),
		}
	};
	for order in [1, 2] {
		let diagnostics = observe(CaseId::Cavity3d, order)?
			.cavity_3d
			.ok_or(CfdError::Assembly("missing cavity probes"))?;
		assert_eq!(diagnostics.sample_queries, 810);
		assert!(diagnostics.sampled_spanwise_velocity_rms.is_finite());
		assert!(observe(CaseId::Cavity2d, order)?.cavity_3d.is_none());
	}
	Ok(())
}
