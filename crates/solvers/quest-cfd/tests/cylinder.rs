#![allow(
	clippy::unwrap_used,
	clippy::arithmetic_side_effects,
	clippy::panic,
	reason = "A checked-in case must assemble and observe its own kind"
)]
use quest_cfd::{
	cases::physical_model::PhysicalModel,
	cases::{CaseId, CaseObservables, CaseRequest, ReferenceRequest},
	geometry::cylinder::{CylinderFlow, CylinderMesh},
};

#[test]
fn dfg_channel_assembles_nonzero_lift_and_balanced_open_flux() {
	let flow = CylinderFlow::new(100, CylinderMesh::default()).unwrap();
	assert!(flow.model.dimension() > 5);
	assert!(flow.model.energy(&flow.initial_state).unwrap() > 0.);
	assert!(flow.model.boundary_residual(&flow.initial_state).unwrap() < 1e-8);
	assert!(flow.model.divergence_residual(&flow.initial_state).unwrap() < 1e-8);
}

#[test]
fn dfg_cylinder_executes_full_dg_reference_with_geometry_evidence() {
	let case = CaseRequest::new(CaseId::Shedding2d)
		.admit()
		.unwrap()
		.assemble()
		.unwrap();
	let reference = case
		.reference(ReferenceRequest {
			dt: 1e-6,
			steps: 2,
			max_work: ReferenceRequest::DEFAULT_MAX_WORK,
		})
		.unwrap();
	assert_eq!(reference.independent_dimension, case.model().dimension());
	let CaseObservables::Cylinder(snapshot) = reference.observables else {
		panic!("a shedding case observes a cylinder")
	};
	assert!(snapshot.maximum_geometry_deviation > 0.);
	assert!(snapshot.maximum_geometry_deviation < 0.5);
	assert!(snapshot.pressure.momentum_residual < 1e-7, "{snapshot:?}");
	assert!(snapshot.boundary_residual < 1e-8);
	assert!(snapshot.drag_coefficient.is_finite());
	assert!(snapshot.lift_coefficient.is_finite());
}

#[test]
fn cylinder_angular_refinement_reduces_declared_geometry_error() {
	let coarse = CylinderFlow::new(100, CylinderMesh::default()).unwrap();
	let fine = CylinderFlow::new(
		100,
		CylinderMesh {
			sectors: 8,
			..CylinderMesh::default()
		},
	)
	.unwrap();
	assert!(fine.maximum_geometry_deviation < coarse.maximum_geometry_deviation);
	assert!(fine.model.dimension() > coarse.model.dimension());
}
