//! Amplitude recipes and coordinate observables: declared costs, identities and values.
#![allow(
	clippy::panic_in_result_fn,
	reason = "Bounded adapter fixtures use explicit test assertions"
)]
use quest_cfd::{
	CfdError, PeriodicBdm1,
	box_geometry::BoxGeometry,
	configuration::ConfigurationGrid,
	kvn_recipe::{CompactBumpRecipe, KvnRecipeLimits},
	physical_model::PhysicalModel,
	physical_observation::{
		PhysicalObservableKind, PhysicalObservableLimits, PreparedPhysicalObservable,
	},
	physical_space::PhysicalSpace,
	probability_observation::KvnKineticEnergy,
	simplex::BoxBoundary,
};

/// Retained bytes, query bytes and query work, recorded on `x86_64` before the adapters
/// implemented the traits. Query bytes the energy never declared were charged as zero.
#[test]
fn declared_costs_match_the_values_recorded_before_the_traits() -> Result<(), CfdError> {
	let limits = KvnRecipeLimits::default();
	let grid = ConfigurationGrid::uniform(5, -0.3, 0.3, 1, 2, 243)?;
	let bump = CompactBumpRecipe::new(&grid, vec![0.; 5], 0.25, limits)?;
	assert_eq!(
		[bump.retained_bytes(), bump.query_bytes(), bump.query_work()],
		[568, 256, 640]
	);
	let energy = KvnKineticEnergy::new(&grid, &PeriodicBdm1::assemble(0.01)?, limits)?;
	assert_eq!(
		[energy.retained_bytes(), 0, energy.query_work()],
		[520, 0, 384]
	);
	let model =
		PhysicalSpace::box_mesh(BoxGeometry::new(2, 1, 1., BoxBoundary::Periodic)?, 0.02, 1)?;
	let grid = ConfigurationGrid::uniform(model.dimension(), -0.2, 0.2, 1, 2, 1024)?;
	for (kind, expected) in [
		(PhysicalObservableKind::Enstrophy, [3320, 672, 4608]),
		(
			PhysicalObservableKind::VelocityComponent {
				point: [0.37, 0.61, 0.],
				component: 0,
			},
			[1960, 672, 1488],
		),
	] {
		let prepared = PreparedPhysicalObservable::box_space(
			&model,
			kind,
			PhysicalObservableLimits::default(),
		)?;
		let observable = prepared.configuration(&grid, limits)?;
		assert_eq!(
			[
				observable.retained_bytes(),
				observable.query_bytes(),
				observable.query_work()
			],
			expected
		);
	}
	Ok(())
}
