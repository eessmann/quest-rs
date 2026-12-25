#![allow(
	clippy::arithmetic_side_effects,
	clippy::indexing_slicing,
	clippy::panic_in_result_fn,
	reason = "Independent finite-distribution and analytic sampling checks"
)]
use quest_cfd::{
	CfdError,
	cases::physical_model::PhysicalModel,
	configuration_space::configuration::ConfigurationGrid,
	geometry::bdm::PeriodicBdm1,
	geometry::box_geometry::BoxGeometry,
	lifting::kvn_recipe::KvnRecipeLimits,
	readout::coordinate_values::CoordinateObservable,
	readout::probability_observation::{
		DiagonalRange, KvnKineticEnergy, SamplingRequest, plan_sampling,
	},
};
#[test]
fn sampling_plan_reserves_both_conditional_mean_and_postselection_tails()
-> Result<(), Box<dyn std::error::Error>> {
	let range = DiagonalRange::new(-2., 3.)?;
	let request = SamplingRequest {
		absolute_error: 0.1,
		failure_probability: 0.01,
		joint_success_lower_bound: 0.125,
		success_bound_provenance: "external analytic joint projector bound",
		max_selected_shots: 1_000_000,
		max_attempted_shots: 10_000_000,
		max_provenance_bytes: 4096,
		systematic_bias_bound: None,
	};
	let plan = plan_sampling(&request, range)?;
	assert!(f64::from(u32::try_from(plan.selected_shots)?) >= 25. / 0.02 * (400_f64).ln());
	assert!(
		0.125 * f64::from(u32::try_from(plan.attempted_shots)?)
			>= 2. * f64::from(u32::try_from(plan.selected_shots)?)
	);
	assert!(0.125 * f64::from(u32::try_from(plan.attempted_shots)?) >= 8. * (200_f64).ln());
	assert!(plan.total_error_bound.is_none());
	assert!(!plan.quantum_measurements_executed);
	assert!(
		plan_sampling(
			&SamplingRequest {
				max_selected_shots: plan.selected_shots - 1,
				..request
			},
			range
		)
		.is_err()
	);
	assert!(
		plan_sampling(
			&SamplingRequest {
				max_attempted_shots: plan.attempted_shots - 1,
				..request
			},
			range
		)
		.is_err()
	);
	for p in [0., -1., 1.01, f64::NAN] {
		assert!(
			plan_sampling(
				&SamplingRequest {
					joint_success_lower_bound: p,
					..request
				},
				range
			)
			.is_err()
		);
	}
	assert!(
		plan_sampling(
			&SamplingRequest {
				success_bound_provenance: " ",
				..request
			},
			range
		)
		.is_err()
	);
	assert!(
		plan_sampling(
			&SamplingRequest {
				absolute_error: f64::MIN_POSITIVE,
				..request
			},
			range
		)
		.is_err()
	);
	assert!(DiagonalRange::new(2., 1.).is_err());
	assert!(DiagonalRange::new(0., f64::INFINITY).is_err());
	let three = DiagonalRange::new(3., 3.)?;
	let constant = plan_sampling(
		&SamplingRequest {
			systematic_bias_bound: Some(0.2),
			..request
		},
		three,
	)?;
	assert_eq!(constant.selected_shots, 1);
	for absolute_error in [f64::MIN_POSITIVE, f64::from_bits(1)] {
		let tiny = plan_sampling(
			&SamplingRequest {
				absolute_error,
				..request
			},
			three,
		)?;
		assert_eq!(tiny.selected_shots, 1);
	}

	assert!(constant.total_error_bound.is_some_and(|x| x >= 0.3));
	Ok(())
}
#[test]
fn kinetic_energy_uses_every_mass_orthonormal_coordinate() -> Result<(), Box<dyn std::error::Error>>
{
	let flow = PeriodicBdm1::assemble(0.01)?;
	let grid = ConfigurationGrid::uniform(5, -0.3, 0.4, 1, 2, 1024)?;
	let energy = KvnKineticEnergy::new(&grid, &flow, KvnRecipeLimits::default())?;
	for i in 0..grid.dimension() {
		let point = grid.point(i).ok_or("point")?;
		let expected = flow.energy(&point)?;
		let value = energy.value(i)?.ok_or("every node is selected")?;
		assert!((value - expected).abs() < 1e-12);
		assert!(energy.range().contains(value));
	}
	assert!(energy.value(grid.dimension()).is_err());
	let smaller = ConfigurationGrid::uniform(4, -1., 1., 1, 1, 1024)?;
	assert!(KvnKineticEnergy::new(&smaller, &flow, KvnRecipeLimits::default()).is_err());
	assert!(
		KvnKineticEnergy::new(
			&grid,
			&flow,
			KvnRecipeLimits {
				max_bytes: 0,
				..KvnRecipeLimits::default()
			}
		)
		.is_err()
	);
	assert!(
		KvnKineticEnergy::new(
			&grid,
			&flow,
			KvnRecipeLimits {
				max_query_work: 0,
				..KvnRecipeLimits::default()
			}
		)
		.is_err()
	);
	Ok(())
}

#[test]
fn box_energy_is_integrated_energy_without_dividing_by_volume()
-> Result<(), Box<dyn std::error::Error>> {
	let model = quest_cfd::physical_space::PhysicalSpace::box_mesh(
		BoxGeometry::new(
			2,
			1,
			2.,
			quest_cfd::geometry::simplex::BoxBoundary::Periodic,
		)?,
		0.1,
		2,
	)?;
	let grid = ConfigurationGrid::uniform(model.dimension(), -0.2, 0.3, 1, 1, 2048)?;
	let energy = KvnKineticEnergy::new(&grid, &model, KvnRecipeLimits::default())?;
	for i in 0..grid.dimension() {
		let point = grid.point(i).ok_or("point")?;
		let value = energy.value(i)?.ok_or("every node is selected")?;
		assert!((model.energy(&point)? - value).abs() < 1e-12);
	}
	Ok(())
}

#[test]
fn a_model_with_another_energy_is_rejected() -> Result<(), Box<dyn std::error::Error>> {
	use quest_cfd::{
		cases::burgers::BurgersDg,
		cases::kdv::KdvDg,
		geometry::cylinder::{CylinderFlow, CylinderMesh},
	};
	let limits = KvnRecipeLimits {
		max_dimension: usize::MAX,
		..KvnRecipeLimits::default()
	};
	let rejection = |model: &dyn PhysicalModel| -> Result<Option<String>, CfdError> {
		let grid = ConfigurationGrid::uniform(model.dimension(), -1., 1., 1, 1, 1 << 27)?;
		Ok(KvnKineticEnergy::new(&grid, model, limits)
			.err()
			.map(|error| error.to_string()))
	};
	assert_eq!(rejection(&BurgersDg::new(4, 1, 0.1)?)?, None);
	// KdV's energy has no factor one half; the cylinder's includes its normal lifting.
	let models: [&dyn PhysicalModel; 2] = [
		&KdvDg::new(2, 2)?,
		&CylinderFlow::new(100, CylinderMesh::default())?.model,
	];
	for model in models {
		assert!(rejection(model)?.is_some_and(|reason| reason.contains("energy is not")));
	}
	Ok(())
}
