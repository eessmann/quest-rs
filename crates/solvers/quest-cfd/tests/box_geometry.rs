//! One admitted box shared by both assemblies and the implicit recipes.
#![allow(
	clippy::panic_in_result_fn,
	reason = "Topology and admission assertions fail these bounded tests directly"
)]
use quest_cfd::{
	CfdError,
	geometry::box_geometry::BoxGeometry,
	geometry::simplex::{BoxBoundary, SimplexBdm},
	physical_space::{
		BoxConstraintRecipe, BoxForceRecipe, ConstraintRecipeLimits, ForceRecipeLimits,
		PhysicalSpace,
	},
};

const LID: BoxBoundary = BoxBoundary::Cavity { lid_speed: 0.7 };

#[test]
fn malformed_boxes_are_rejected_before_any_assembly() {
	for (dimension, subdivisions, extent, boundary) in [
		(4, 1, 1., BoxBoundary::Periodic),
		(2, 0, 1., BoxBoundary::Periodic),
		(2, 1, 0., BoxBoundary::Periodic),
		(2, 1, f64::INFINITY, BoxBoundary::Periodic),
		(2, 1, 1., BoxBoundary::Mixed),
		(
			2,
			1,
			1.,
			BoxBoundary::Cavity {
				lid_speed: f64::NAN,
			},
		),
	] {
		assert!(BoxGeometry::new(dimension, subdivisions, extent, boundary).is_err());
	}
}

#[test]
fn topology_counts_match_both_assemblies() -> Result<(), CfdError> {
	for dimension in [2, 3] {
		for boundary in [BoxBoundary::Periodic, LID] {
			let geometry = BoxGeometry::new(dimension, 1, 1., boundary)?;
			let simplex = SimplexBdm::box_mesh(geometry, 0.)?;
			let first = simplex.diagnostics();
			assert_eq!(
				geometry.chart_dimensions(1)?,
				(first.local_velocity_dimension, first.constraint_rank)
			);
			let space = PhysicalSpace::box_mesh(geometry, 0., 2)?;
			let second = space.diagnostics();
			assert_eq!(
				geometry.chart_dimensions(2)?,
				(second.local_velocity_dimension, second.constraint_rank)
			);
			assert!(geometry.chart_dimensions(3).is_err());
		}
	}
	// Counted, not assembled: 6 * 100^3 tetrahedra of twelve coefficients.
	let (local, rank) = BoxGeometry::new(3, 100, 1., BoxBoundary::Periodic)?.chart_dimensions(1)?;
	assert_eq!((local, rank), (72_000_000, 41_999_999));
	Ok(())
}

#[test]
fn the_implicit_force_takes_its_lid_from_the_admitted_box() -> Result<(), CfdError> {
	let geometry = BoxGeometry::new(2, 1, 1., LID)?;
	let constraints = BoxConstraintRecipe::new(geometry, 1, ConstraintRecipeLimits::default())?;
	let recipe = BoxForceRecipe::new(&constraints, 0.1, ForceRecipeLimits::default())?;
	let dense = SimplexBdm::box_mesh(geometry, 0.1)?;
	let rest = PhysicalSpace::box_mesh(geometry, 0.1, 1)?
		.momentum_force(&vec![0.; dense.diagnostics().local_velocity_dimension])?;
	let mut implicit = Vec::new();
	for cell in 0..constraints.cell_count() {
		let force = recipe.cell_force(cell, &mut |_| Ok([0.; 30]))?;
		implicit.extend(
			force
				.into_iter()
				.take(constraints.local_velocity_dimension()),
		);
	}
	assert!(rest.iter().any(|force| force.abs() > 1e-3));
	assert_eq!(implicit.len(), rest.len());
	for (a, b) in implicit.iter().zip(&rest) {
		assert!((a - b).abs() < 1e-12);
	}
	Ok(())
}
