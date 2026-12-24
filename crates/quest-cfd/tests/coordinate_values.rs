//! Amplitude recipes and coordinate observables: declared costs, identities and values.
#![allow(
	clippy::arithmetic_side_effects,
	clippy::indexing_slicing,
	clippy::panic_in_result_fn,
	reason = "Bounded adapter fixtures use explicit test assertions"
)]
use quest_cfd::{
	CfdError,
	cases::physical_model::PhysicalModel,
	configuration_space::configuration::ConfigurationGrid,
	geometry::bdm::PeriodicBdm1,
	geometry::box_geometry::BoxGeometry,
	geometry::simplex::BoxBoundary,
	histories::history::HistorySystem,
	histories::temporal_layout::{TemporalGrid, TemporalOrder},
	lifting::kvn_recipe::{CompactBumpRecipe, KvnRecipeLimits},
	physical_space::PhysicalSpace,
	readout::coordinate_values::{
		AmplitudeRecipe, BasisIndicator, ConstantObservable, CoordinateObservable, DataIdentity,
		QueryCosts, StoredAmplitudes,
	},
	readout::physical_observation::{
		PhysicalObservableKind, PhysicalObservableLimits, PreparedPhysicalObservable,
	},
	readout::probability_observation::{
		DiagonalRange, HistoryProjection, KvnKineticEnergy, SHOT_DECODE_WORK, SamplingRequest,
	},
	readout::temporal_observation::{TemporalInterpolation, TemporalInterpolationLimits},
	resources::constructed::{
		ConstructedResourceLimits, ConstructedResourceReport, InverseResourceRequest,
		ObservationResourceRequest, constructed_history_resources,
	},
};
use quest_numerics::{Complex64, SparseFormat, SparseLimits, SparseMatrix};
use std::cell::RefCell;
mod support;
use support::{TestObservable, TestRecipe, layout};

/// Every identity differs from every other.
fn assert_distinct(identities: &[DataIdentity]) {
	for (index, identity) in identities.iter().enumerate() {
		assert!(
			!identities[..index].contains(identity),
			"identity {index} repeats an earlier one"
		);
	}
}

#[test]
fn an_identity_depends_on_its_tag_and_on_every_word_in_order() {
	let identity = |tag: &str, words: [u64; 2]| {
		DataIdentity::hasher(tag)
			.word(words[0])
			.word(words[1])
			.finish()
	};
	assert_eq!(identity("a", [1, 2]), identity("a", [1, 2]));
	let borrowed = identity("a", [1, 2]);
	assert_distinct(&[
		borrowed,
		identity("b", [1, 2]),
		identity("a", [2, 1]),
		identity("a", [1, 3]),
		DataIdentity::hasher("a").identity(borrowed).finish(),
		// Adjacent lists keep their boundary.
		DataIdentity::hasher("a").words([1, 2]).words([3]).finish(),
		DataIdentity::hasher("a").words([1]).words([2, 3]).finish(),
	]);
}

#[test]
fn stored_amplitudes_read_the_slice_and_hash_every_value() -> Result<(), CfdError> {
	let mut values = [
		Complex64::new(0.5, -0.25),
		Complex64::new(0., 2.),
		Complex64::new(-1., 0.),
	];
	let first = StoredAmplitudes::new(&values);
	assert_eq!(first.dimension(), 3);
	assert_eq!(first.amplitude(1)?, Complex64::new(0., 2.));
	assert!(first.amplitude(3).is_err());
	assert_eq!(
		first.costs().retained_bytes,
		3 * 16 + size_of::<StoredAmplitudes<'_>>()
	);
	assert_eq!(
		first.identity(),
		StoredAmplitudes::new(&values.clone()).identity()
	);
	let mut identities = vec![
		first.identity(),
		StoredAmplitudes::new(&values[..2]).identity(),
	];
	values[2].im = f64::from_bits(1);
	identities.push(StoredAmplitudes::new(&values).identity());
	assert_distinct(&identities);
	Ok(())
}

#[test]
fn a_basis_indicator_is_one_at_its_coordinate_and_zero_elsewhere() -> Result<(), CfdError> {
	let indicator = BasisIndicator::new(3, 1)?;
	assert_eq!(indicator.dimension(), 3);
	assert_eq!(
		(0..3)
			.map(|index| indicator.value(index))
			.collect::<Result<Vec<_>, _>>()?,
		[Some(0.), Some(1.), Some(0.)]
	);
	assert!(indicator.value(3).is_err());
	assert_eq!(
		[indicator.range().lower(), indicator.range().upper()],
		[0., 1.]
	);
	assert!(BasisIndicator::new(3, 3).is_err());
	assert!(BasisIndicator::new(0, 0).is_err());
	assert_eq!(indicator.identity(), BasisIndicator::new(3, 1)?.identity());
	assert_distinct(&[
		indicator.identity(),
		BasisIndicator::new(3, 2)?.identity(),
		BasisIndicator::new(4, 1)?.identity(),
	]);
	Ok(())
}

#[test]
fn a_constant_observable_selects_every_coordinate() -> Result<(), CfdError> {
	let constant = ConstantObservable::new(2, -1.5)?;
	assert_eq!(constant.dimension(), 2);
	assert_eq!([constant.value(0)?, constant.value(1)?], [Some(-1.5); 2]);
	assert!(constant.value(2).is_err());
	assert_eq!(
		[constant.range().lower(), constant.range().upper()],
		[-1.5, -1.5]
	);
	for value in [f64::NAN, f64::INFINITY] {
		assert!(ConstantObservable::new(2, value).is_err());
	}
	assert_eq!(
		constant.identity(),
		ConstantObservable::new(2, -1.5)?.identity()
	);
	assert_distinct(&[
		constant.identity(),
		ConstantObservable::new(2, 1.5)?.identity(),
		ConstantObservable::new(3, -1.5)?.identity(),
	]);
	Ok(())
}

/// The same words under two types' tags.
#[test]
fn equal_numbers_in_two_adapter_types_have_different_identities() -> Result<(), CfdError> {
	assert_ne!(
		BasisIndicator::new(3, 1)?.identity(),
		ConstantObservable::new(3, f64::from_bits(1))?.identity()
	);
	let grid = ConfigurationGrid::uniform(5, -0.3, 0.3, 1, 2, 243)?;
	let limits = KvnRecipeLimits::default();
	assert_ne!(
		KvnKineticEnergy::new(&grid, &PeriodicBdm1::assemble(0.01)?, limits)?.identity(),
		grid.identity()
	);
	Ok(())
}

#[test]
fn kvn_adapters_derive_their_identities_from_the_grid_and_their_own_data() -> Result<(), CfdError> {
	let limits = KvnRecipeLimits::default();
	let flow = PeriodicBdm1::assemble(0.01)?;
	let grid = |lower, upper, cells, order| {
		ConfigurationGrid::uniform(5, lower, upper, cells, order, 1 << 15)
	};
	let bump = |grid: &ConfigurationGrid, first: f64, width| {
		Ok::<_, CfdError>(
			CompactBumpRecipe::new(grid, vec![first, 0., 0., 0., 0.], width, limits)?.identity(),
		)
	};
	let energy = |grid: &ConfigurationGrid| {
		Ok::<_, CfdError>(KvnKineticEnergy::new(grid, &flow, limits)?.identity())
	};
	let base = grid(-0.3, 0.3, 1, 2)?;
	assert_eq!(bump(&base, 0., 0.25)?, bump(&base.clone(), 0., 0.25)?);
	assert_eq!(energy(&base)?, energy(&base.clone())?);
	let mut bumps = vec![
		bump(&base, 0., 0.25)?,
		bump(&base, 1e-9, 0.25)?,
		bump(&base, 0., 0.4)?,
	];
	let mut energies = vec![energy(&base)?];
	for changed in [
		grid(-0.31, 0.3, 1, 2)?,
		grid(-0.3, 0.31, 1, 2)?,
		grid(-0.3, 0.3, 2, 2)?,
		// As many nodes per axis as two cells of order two.
		grid(-0.3, 0.3, 3, 1)?,
	] {
		bumps.push(bump(&changed, 0., 0.4)?);
		energies.push(energy(&changed)?);
	}
	assert_distinct(&bumps);
	assert_distinct(&energies);
	Ok(())
}

#[test]
fn a_physical_observable_hashes_its_kernel_coefficients() -> Result<(), CfdError> {
	let model =
		PhysicalSpace::box_mesh(BoxGeometry::new(2, 1, 1., BoxBoundary::Periodic)?, 0.02, 1)?;
	let grid = ConfigurationGrid::uniform(model.dimension(), -0.2, 0.2, 1, 2, 1024)?;
	let identity = |grid: &ConfigurationGrid, x| {
		let probe = PreparedPhysicalObservable::box_space(
			&model,
			PhysicalObservableKind::VelocityComponent {
				point: [x, 0.61, 0.],
				component: 0,
			},
			PhysicalObservableLimits::default(),
		)?;
		Ok::<_, CfdError>(
			probe
				.configuration(grid, KvnRecipeLimits::default())?
				.identity(),
		)
	};
	assert_eq!(identity(&grid, 0.37)?, identity(&grid, 0.37)?);
	assert_distinct(&[
		identity(&grid, 0.37)?,
		// Another probe point changes only the captured coefficients.
		identity(&grid, 0.38)?,
		identity(
			&ConfigurationGrid::uniform(model.dimension(), -0.2, 0.3, 1, 2, 1024)?,
			0.37,
		)?,
	]);
	Ok(())
}

/// The accessors that `costs()` replaced gave 568 retained bytes. The recipe has since kept its
/// norm, which is eight bytes more. The query costs are as they were.
#[test]
fn the_bump_declares_its_recorded_costs_and_its_kept_norm() -> Result<(), CfdError> {
	let grid = ConfigurationGrid::uniform(5, -0.3, 0.3, 1, 2, 243)?;
	let bump = CompactBumpRecipe::new(&grid, vec![0.; 5], 0.25, KvnRecipeLimits::default())?;
	assert_eq!(bump.costs(), costs(568 + size_of::<f64>(), 256, 640));
	Ok(())
}

/// Recorded on `x86_64` from the accessors that `costs()` replaced. The energy never declared
/// query bytes, and its callers charged none.
#[test]
fn observable_costs_match_the_values_recorded_before_the_traits() -> Result<(), CfdError> {
	let limits = KvnRecipeLimits::default();
	let grid = ConfigurationGrid::uniform(5, -0.3, 0.3, 1, 2, 243)?;
	let energy = KvnKineticEnergy::new(&grid, &PeriodicBdm1::assemble(0.01)?, limits)?;
	assert_eq!(energy.costs(), costs(520, 0, 384));
	let model =
		PhysicalSpace::box_mesh(BoxGeometry::new(2, 1, 1., BoxBoundary::Periodic)?, 0.02, 1)?;
	let grid = ConfigurationGrid::uniform(model.dimension(), -0.2, 0.2, 1, 2, 1024)?;
	for (kind, expected) in [
		(PhysicalObservableKind::Enstrophy, costs(3320, 672, 4608)),
		(
			PhysicalObservableKind::VelocityComponent {
				point: [0.37, 0.61, 0.],
				component: 0,
			},
			costs(1960, 672, 1488),
		),
	] {
		let prepared = PreparedPhysicalObservable::box_space(
			&model,
			kind,
			PhysicalObservableLimits::default(),
		)?;
		assert_eq!(prepared.configuration(&grid, limits)?.costs(), expected);
	}
	Ok(())
}

#[test]
fn no_observable_declares_more_selection_work_than_query_work() -> Result<(), CfdError> {
	let limits = KvnRecipeLimits::default();
	let model = PhysicalSpace::box_mesh(
		BoxGeometry::new(2, 1, 1., BoxBoundary::Cavity { lid_speed: 0. })?,
		0.02,
		1,
	)?;
	let grid = ConfigurationGrid::uniform(model.dimension(), -0.2, 0.2, 1, 1, 1024)?;
	let probe = PreparedPhysicalObservable::box_space(
		&model,
		PhysicalObservableKind::VelocityComponent {
			point: [0.37, 0.23, 0.],
			component: 0,
		},
		PhysicalObservableLimits::default(),
	)?;
	let observables: [&dyn CoordinateObservable; 4] = [
		&BasisIndicator::new(3, 0)?,
		&ConstantObservable::new(3, 1.)?,
		&KvnKineticEnergy::new(&grid, &model, limits)?,
		&probe.configuration(&grid, limits)?,
	];
	for observable in observables {
		assert!(observable.selection_work() <= observable.costs().query_work);
	}
	Ok(())
}

const fn costs(retained_bytes: usize, query_bytes: usize, query_work: usize) -> QueryCosts {
	QueryCosts {
		retained_bytes,
		query_bytes,
		query_work,
	}
}

#[test]
fn an_interpolation_admits_the_passed_recipe_on_top_of_its_own_costs() -> Result<(), CfdError> {
	// Two coordinates at three nodes, so one interpolated amplitude reads the recipe three times.
	let weights =
		layout(2, &TemporalGrid::new(1., 1, TemporalOrder::Dg2)?)?.interpolation(0, 0.25)?;
	let own =
		TemporalInterpolation::new(weights, TemporalInterpolationLimits::default())?.resources();
	let declared = costs(1000, 200, 30);
	let recipe = TestRecipe::new(6, |_| Ok(Complex64::new(1., 0.))).costing(declared);
	let external_retained_bytes = 50;
	let bytes = own.query_peak_bytes + 50 + 1000 + 200;
	let work = own.query_work + 3 * 30;
	for (max_bytes, max_query_work, admitted) in [
		(bytes - 1, work, false),
		(bytes, work - 1, false),
		(bytes, work, true),
	] {
		let before = recipe.queries();
		let interpolation = TemporalInterpolation::new(
			weights,
			TemporalInterpolationLimits {
				max_bytes,
				max_query_work,
				external_retained_bytes,
				..Default::default()
			},
		)?;
		assert_eq!(interpolation.amplitude(1, &recipe).is_ok(), admitted);
		assert_eq!(recipe.queries() - before, if admitted { 3 } else { 0 });
	}
	Ok(())
}

#[test]
fn one_interpolation_judges_each_recipe_by_its_own_costs() -> Result<(), CfdError> {
	let weights =
		layout(2, &TemporalGrid::new(1., 1, TemporalOrder::Dg1)?)?.interpolation(0, 0.5)?;
	let interpolation = TemporalInterpolation::new(
		weights,
		TemporalInterpolationLimits {
			max_query_work: 1000,
			..Default::default()
		},
	)?;
	let one = |_| Ok(Complex64::new(1., 0.));
	let cheap = TestRecipe::new(4, one);
	let dear = TestRecipe::new(4, one).costing(costs(0, 0, 1000));
	assert!(interpolation.amplitude(0, &dear).is_err());
	assert_eq!(dear.queries(), 0);
	assert_eq!(interpolation.amplitude(0, &cheap)?, Complex64::new(1., 0.));
	Ok(())
}

#[test]
fn an_interpolation_reads_a_whole_history_and_rejects_any_other_length() -> Result<(), CfdError> {
	let weights =
		layout(2, &TemporalGrid::new(1., 1, TemporalOrder::Dg1)?)?.interpolation(0, 0.5)?;
	let interpolation =
		TemporalInterpolation::new(weights, TemporalInterpolationLimits::default())?;
	for dimension in [2, 3, 5] {
		let recipe = TestRecipe::new(dimension, |_| Ok(Complex64::new(1., 0.)));
		assert!(interpolation.amplitude(0, &recipe).is_err());
		assert_eq!(recipe.queries(), 0);
	}
	Ok(())
}

/// Two unchanging coordinates at two temporal nodes, so four history rows.
fn stored_history() -> Result<HistorySystem, CfdError> {
	HistorySystem::assemble(
		&SparseMatrix::from_triplets(2, 2, SparseFormat::Csr, vec![], SparseLimits::default())?,
		&[Complex64::new(1., 0.), Complex64::new(0., 0.)],
		&TemporalGrid::new(0.1, 1, TemporalOrder::Dg1)?,
		SparseLimits::default(),
	)
}
fn observe(
	history: &HistorySystem,
	selection: HistoryProjection,
	observable: &dyn CoordinateObservable,
	max_validation_work: u64,
) -> Result<ConstructedResourceReport, CfdError> {
	constructed_history_resources(
		history,
		ConstructedResourceLimits::default(),
		Some(InverseResourceRequest {
			approximation_tolerance: 0.1,
			max_degree: 255,
			..InverseResourceRequest::default()
		}),
		Some(ObservationResourceRequest {
			sampling: SamplingRequest {
				absolute_error: 0.5,
				failure_probability: 0.1,
				joint_success_lower_bound: 0.1,
				success_bound_provenance: "external probability hypothesis",
				max_selected_shots: 1000,
				max_attempted_shots: 100_000,
				max_provenance_bytes: 1024,
				systematic_bias_bound: None,
			},
			description: "test observable",
			selection,
			observable,
			max_validation_work,
		}),
	)
}

#[test]
fn resource_validation_admits_the_passed_observable_at_its_declared_work() -> Result<(), CfdError> {
	let history = stored_history()?;
	let half = |_| Ok(Some(0.5));
	let observable =
		TestObservable::new(2, DiagonalRange::new(0., 1.)?, half).costing(costs(0, 0, 17));
	// Two passes over four rows, each charged 128 for the scan and 17 for the query.
	let declared = 2 * 4 * (128 + 17);
	let report = observe(
		&history,
		HistoryProjection::CoefficientProjection,
		&observable,
		declared - 1,
	)?;
	assert!(report.sampling.is_none() && report.sampling_rejection.is_some());
	assert_eq!(observable.queries(), 0);
	let report = observe(
		&history,
		HistoryProjection::CoefficientProjection,
		&observable,
		declared,
	)?;
	assert_eq!(report.sampling_rejection, None);
	assert_eq!(observable.queries(), 8);
	assert_eq!(report.observation_identity, Some(observable.identity()));
	let sampling = report
		.sampling
		.ok_or(CfdError::Assembly("sampling cost missing"))?;
	assert_eq!(sampling.validation_queries, 8);
	assert_eq!(sampling.validation_work, declared);
	Ok(())
}

#[test]
fn resource_validation_reads_the_selected_node_at_its_own_coordinates() -> Result<(), CfdError> {
	let history = stored_history()?;
	let queried = RefCell::new(Vec::new());
	let mut observable = TestObservable::new(2, DiagonalRange::new(0., 1.)?, |index| {
		queried.borrow_mut().push(index);
		Ok((index == 1).then_some(1.))
	})
	.costing(costs(0, 0, 9));
	observable.selection_work = 5;
	let report = observe(
		&history,
		HistoryProjection::TemporalNode(history.layout().final_node()),
		&observable,
		1_000_000,
	)?;
	assert_eq!(*queried.borrow(), [0, 1, 0, 1]);
	let sampling = report
		.sampling
		.ok_or(CfdError::Assembly("sampling cost missing"))?;
	assert_eq!(sampling.validation_queries, 4);
	assert_eq!(sampling.validation_work, 2 * 4 * 128 + 4 * 9);
	assert_eq!(SHOT_DECODE_WORK, 16);
	assert_eq!(
		sampling.classical_attempt_selection_work,
		sampling.attempted_shots * (16 + 5)
	);
	assert_eq!(
		sampling.classical_selected_observable_work,
		sampling.selected_shots * 9
	);
	Ok(())
}

#[test]
fn resource_validation_rejects_a_foreign_shape_before_any_query() -> Result<(), CfdError> {
	let history = stored_history()?;
	let half = |_| Ok(Some(0.5));
	let range = DiagonalRange::new(0., 1.)?;
	let history_sized = TestObservable::new(4, range, half);
	assert!(
		observe(
			&history,
			HistoryProjection::CoefficientProjection,
			&history_sized,
			1_000_000
		)
		.is_err()
	);
	assert_eq!(history_sized.queries(), 0);
	let observable = TestObservable::new(2, range, half);
	let foreign = layout(2, &TemporalGrid::new(0.2, 1, TemporalOrder::Dg1)?)?.final_node();
	assert!(
		observe(
			&history,
			HistoryProjection::TemporalNode(foreign),
			&observable,
			1_000_000
		)
		.is_err()
	);
	assert_eq!(observable.queries(), 0);
	Ok(())
}
