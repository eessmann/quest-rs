//! One request, admitted once, lifts a case into one value that hides which lift it is.
//!
//! Where the two lifts differ, these tests check that the difference shows. They never expect
//! the two to agree on a number.
#![allow(
	clippy::arithmetic_side_effects,
	clippy::float_cmp,
	clippy::indexing_slicing,
	clippy::panic,
	clippy::panic_in_result_fn,
	clippy::suboptimal_flops,
	reason = "Fixed small lifts, literal expectations and typed readouts"
)]
use quest_cfd::{
	CfdError,
	cases::{Case, CaseId, CaseRequest, HistoryDefaults, ReferenceRequest},
	histories::stream_history::HistoryStreamLimits,
	histories::temporal_layout::{TemporalGrid, TemporalNode, TemporalOrder},
	lift::{
		AdapterEvidence, CarlemanDegreeOne, CarlemanLift, EnsembleError, EnsembleKind,
		EnsembleReadout, EstimateAllowances, Lift, LiftAdapter, LiftEstimate, LiftKind, LiftLimits,
		LiftOutcome, LiftReadout, LiftRequest, LiftedError, MomentError, MomentReadout,
		ReadoutTime, carleman::ScaleSource,
	},
	readout::coordinate_values::CoordinateObservable,
	resources::constructed::{ConstructedResourceLimits, constructed_history_resources},
};
use quest_numerics::{Complex64, SparseLimits};
use std::collections::BTreeMap;

const fn kvn() -> LiftRequest {
	LiftRequest::new(LiftKind::Kvn)
}
const fn carleman() -> LiftRequest {
	LiftRequest::new(LiftKind::Carleman)
}
/// The Carleman lift of a sampled ensemble.
fn moments() -> LiftRequest {
	LiftRequest {
		ensemble: Some(EnsembleKind::Sampled),
		..LiftRequest::new(LiftKind::Carleman)
	}
}
fn rejection(request: &LiftRequest) -> String {
	match request.admit() {
		Ok(_) => panic!("{request:?} was admitted"),
		Err(error) => error.to_string(),
	}
}

#[test]
fn admission_names_each_field_its_lift_or_ensemble_does_not_take() -> Result<(), CfdError> {
	for (request, field) in [
		(
			LiftRequest {
				carleman_order: Some(2),
				..kvn()
			},
			"carleman_order",
		),
		(
			LiftRequest {
				carleman_scale: Some(1.),
				..kvn()
			},
			"carleman_scale",
		),
		(
			LiftRequest {
				certify_carleman: true,
				..kvn()
			},
			"certify_carleman",
		),
		(
			LiftRequest {
				configuration_extent: Some(1.),
				..carleman()
			},
			"configuration_extent",
		),
		(
			LiftRequest {
				configuration_cells: Some(2),
				..carleman()
			},
			"configuration_cells",
		),
		(
			LiftRequest {
				configuration_order: Some(1),
				..carleman()
			},
			"configuration_order",
		),
		(
			LiftRequest {
				regularization_width: Some(1.2),
				..carleman()
			},
			"regularization_width",
		),
		(
			LiftRequest {
				certify_carleman: true,
				..moments()
			},
			"certify_carleman",
		),
		(
			LiftRequest {
				ensemble: Some(EnsembleKind::Point),
				..kvn()
			},
			"ensemble",
		),
	] {
		let reason = rejection(&request);
		assert!(reason.contains(field), "{field}: {reason}");
		assert!(
			reason
				.to_lowercase()
				.contains(&request.kind.name().to_lowercase()),
			"{reason}"
		);
	}
	// A sampled ensemble brings its fields to either lift.
	LiftRequest {
		configuration_extent: Some(0.2),
		configuration_cells: Some(1),
		configuration_order: Some(2),
		regularization_width: Some(0.55),
		..moments()
	}
	.admit()?;
	Ok(())
}

#[test]
fn admission_names_each_value_it_cannot_use() {
	let mut rejected = Vec::new();
	for value in [0., -1., f64::NAN, f64::INFINITY] {
		rejected.extend([
			(
				LiftRequest {
					configuration_extent: Some(value),
					..kvn()
				},
				"configuration_extent",
			),
			(
				LiftRequest {
					regularization_width: Some(value),
					..moments()
				},
				"regularization_width",
			),
			(
				LiftRequest {
					carleman_scale: Some(value),
					..carleman()
				},
				"carleman_scale",
			),
		]);
	}
	for value in [f64::NAN, f64::NEG_INFINITY] {
		rejected.push((
			LiftRequest {
				center: Some(vec![0., value]),
				..kvn()
			},
			"center",
		));
	}
	rejected.push((
		LiftRequest {
			configuration_cells: Some(0),
			..kvn()
		},
		"configuration_cells",
	));
	for order in [0, 3] {
		rejected.push((
			LiftRequest {
				configuration_order: Some(order),
				..kvn()
			},
			"configuration_order",
		));
	}
	for order in [0, 65] {
		rejected.push((
			LiftRequest {
				carleman_order: Some(order),
				..carleman()
			},
			"carleman_order",
		));
	}
	rejected.push((
		LiftRequest {
			certify_carleman: true,
			carleman_scale: Some(1.),
			..carleman()
		},
		"certify_carleman",
	));
	for (request, field) in rejected {
		let reason = rejection(&request);
		assert!(reason.contains(field), "{field}: {reason}");
	}
}

#[test]
fn a_bare_kind_takes_its_defaults_and_leaves_every_other_field_out() -> Result<(), CfdError> {
	assert_eq!(
		kvn().admit()?.request(),
		&LiftRequest {
			ensemble: Some(EnsembleKind::Sampled),
			configuration_extent: Some(1.),
			configuration_cells: Some(2),
			configuration_order: Some(1),
			regularization_width: Some(1.2),
			..kvn()
		}
	);
	assert_eq!(
		carleman().admit()?.request(),
		&LiftRequest {
			ensemble: Some(EnsembleKind::Point),
			carleman_order: Some(4),
			..carleman()
		}
	);
	assert_eq!(
		moments().admit()?.request(),
		&LiftRequest {
			configuration_extent: Some(1.),
			configuration_cells: Some(2),
			configuration_order: Some(1),
			regularization_width: Some(1.2),
			carleman_order: Some(4),
			..moments()
		}
	);
	Ok(())
}

#[test]
fn a_case_brings_its_own_history_defaults() -> Result<(), CfdError> {
	assert_eq!(
		CaseRequest::new(CaseId::Burgers)
			.admit()?
			.history_defaults(),
		HistoryDefaults {
			horizon: 0.1,
			slabs: 2
		}
	);
	assert_eq!(
		CaseRequest::new(CaseId::Tgv3d).admit()?.history_defaults(),
		HistoryDefaults {
			horizon: 0.01,
			slabs: 1
		}
	);
	Ok(())
}

fn allowances() -> EstimateAllowances {
	EstimateAllowances {
		slabs: 10,
		temporal_coefficients: 2,
		auxiliary_qubits: 16,
		statevector_budget_bytes: "268435456".into(),
	}
}

#[test]
fn both_lifts_are_estimated_from_a_cases_dimensions_alone() -> Result<(), CfdError> {
	let dimensions = |request: CaseRequest| Ok::<_, CfdError>(request.admit()?.dimensions());
	let smoke = dimensions(CaseRequest::new(CaseId::Smoke))?;
	let LiftEstimate::Kvn {
		configuration_coefficients_per_axis,
		decimal: Some(decimal),
		symbolic,
		..
	} = kvn().admit()?.estimate(smoke, &allowances())?
	else {
		panic!("a KvN estimate");
	};
	// Two cells of two nodes on each of five axes, over ten elements of two temporal nodes.
	assert_eq!(configuration_coefficients_per_axis, 4);
	assert_eq!(decimal.independent_dimension, 5);
	assert_eq!(decimal.configuration_dimension, "1024");
	assert_eq!(decimal.history_dimension, "20480");
	assert!(decimal.status.contains("estimate-only"));
	assert_eq!(symbolic.independent_dimension, 5);
	for (case, order, coordinates, dimension) in [
		(CaseRequest::new(CaseId::Smoke), None, 5, "125"),
		(CaseRequest::new(CaseId::Kdv), Some(2), 24, "324"),
		(
			CaseRequest {
				order: Some(2),
				..CaseRequest::new(CaseId::Tgv3d)
			},
			Some(1),
			85,
			"85",
		),
	] {
		for request in [carleman(), moments()] {
			let request = LiftRequest {
				carleman_order: order,
				..request
			};
			let LiftEstimate::Carleman {
				order: admitted,
				representation,
			} = request
				.admit()?
				.estimate(dimensions(case)?, &allowances())?
			else {
				panic!("a Carleman estimate");
			};
			assert_eq!(admitted, order.unwrap_or(4));
			assert_eq!(representation.independent_dimension, coordinates);
			assert_eq!(representation.configuration_dimension, dimension);
		}
	}
	let certified = LiftRequest {
		certify_carleman: true,
		..carleman()
	};
	assert!(
		certified
			.admit()?
			.estimate(smoke, &allowances())
			.is_err_and(|error| error.to_string().contains("certify_carleman"))
	);
	Ok(())
}

#[test]
fn lift_and_ensemble_kinds_parse_the_names_they_print() -> Result<(), CfdError> {
	for kind in LiftKind::ALL {
		assert_eq!(kind.to_string().parse::<LiftKind>()?, kind);
	}
	for kind in EnsembleKind::ALL {
		assert_eq!(kind.to_string().parse::<EnsembleKind>()?, kind);
	}
	assert!("carlemann".parse::<LiftKind>().is_err());
	assert!("cloud".parse::<EnsembleKind>().is_err());
	Ok(())
}

/// A centre near rest, on a grid small enough for every sample to matter.
const CENTER: [f64; 5] = [0.04, -0.03, 0.02, 0.05, -0.01];
const WIDTH: f64 = 0.55;
/// One cell of order two on `[-0.2, 0.2]`: three nodes per axis, and their relative weights.
const NODES: [f64; 3] = [-0.2, 0., 0.2];
const WEIGHTS: [f64; 3] = [1., 4., 1.];

/// The smoke case's sampled ensemble of 243 states, for either lift.
fn sampled(kind: LiftKind) -> LiftRequest {
	LiftRequest {
		ensemble: Some(EnsembleKind::Sampled),
		center: Some(CENTER.to_vec()),
		configuration_extent: Some(0.2),
		configuration_cells: Some(1),
		configuration_order: Some(2),
		regularization_width: Some(WIDTH),
		carleman_order: (kind == LiftKind::Carleman).then_some(2),
		..LiftRequest::new(kind)
	}
}
/// Every sample of that ensemble with its probability, from the bump's definition alone.
fn samples(center: [f64; 5]) -> Vec<(f64, [f64; 5])> {
	let mut samples = Vec::new();
	for index in 0..243_usize {
		let digits = [1, 3, 9, 27, 81].map(|stride| index / stride % 3);
		let state = digits.map(|digit| NODES[digit]);
		let mut mass = 1.;
		for axis in 0..5 {
			let r = (state[axis] - center[axis]) / WIDTH;
			mass *= WEIGHTS[digits[axis]] * (-2. / (1. - r * r)).exp();
		}
		samples.push((mass, state));
	}
	let total: f64 = samples.iter().map(|(mass, _)| mass).sum();
	for (mass, _) in &mut samples {
		*mass /= total;
	}
	samples
}
/// The expectation of one quantity over those samples.
fn expectation(center: [f64; 5], quantity: impl Fn(&[f64; 5]) -> f64) -> f64 {
	samples(center)
		.iter()
		.map(|(probability, state)| probability * quantity(state))
		.sum()
}
fn assemble(request: CaseRequest) -> Result<Case, CfdError> {
	request.admit()?.assemble()
}
fn smoke() -> Result<Case, CfdError> {
	assemble(CaseRequest::new(CaseId::Smoke))
}
fn burgers() -> Result<Case, CfdError> {
	assemble(CaseRequest {
		cells: Some(2),
		..CaseRequest::new(CaseId::Burgers)
	})
}
fn grid(horizon: f64) -> Result<TemporalGrid, CfdError> {
	TemporalGrid::new(horizon, 2, TemporalOrder::Dg1)
}
fn lift<'case>(
	request: &LiftRequest,
	case: &'case Case,
	grid: &TemporalGrid,
) -> Result<Lift<'case>, CfdError> {
	match request.admit()?.lift(case, grid, LiftLimits::default())? {
		LiftOutcome::Lifted(lift) => Ok(lift),
		LiftOutcome::ExactZero(_) => panic!("an exact-zero trajectory"),
	}
}
/// A history whose node `node` holds the lift's initial state, and zero everywhere else.
fn initial_history(lift: &Lift<'_>, node: TemporalNode) -> Result<Vec<Complex64>, CfdError> {
	let mut history = vec![Complex64::new(0., 0.); node.layout().dimension()];
	for (index, value) in history[node.node_block()].iter_mut().enumerate() {
		*value = lift.initial().amplitude(index)?;
	}
	Ok(history)
}
fn close(name: &str, actual: &[f64], expected: &[f64], tolerance: f64) {
	assert!(
		actual.len() == expected.len()
			&& actual
				.iter()
				.zip(expected)
				.all(|(a, b)| (a - b).abs() <= tolerance),
		"{name}: {actual:?} is not {expected:?}"
	);
}

#[test]
fn the_stored_and_streamed_sides_are_built_apart_and_agree() -> Result<(), CfdError> {
	let smoke = smoke()?;
	let burgers = burgers()?;
	let point = LiftRequest {
		carleman_order: Some(3),
		..carleman()
	};
	for (request, case) in [
		(sampled(LiftKind::Kvn), &smoke),
		(sampled(LiftKind::Carleman), &smoke),
		(point, &burgers),
	] {
		let lift = lift(&request, case, &grid(0.01)?)?;
		let stored = lift.stored_history(SparseLimits::default())?;
		let streamed = lift.streamed_history(HistoryStreamLimits::default())?;
		assert_eq!(stored.layout(), streamed.layout());
		assert_eq!(stored.layout().configuration_dimension(), lift.dimension());
		assert_eq!(lift.initial().dimension(), lift.dimension());
		let mut entries = BTreeMap::new();
		for (row, column, value) in stored.operator().entries() {
			*entries.entry((row, column)).or_insert(0.) += value.re;
		}
		for row in 0..streamed.dimension() {
			let streamed_rhs = streamed.rhs_value(row, |index| lift.initial().amplitude(index))?;
			assert!(
				(stored.rhs()[row] - streamed_rhs).norm() < 1e-14,
				"{request:?} right-hand side {row}"
			);
			for entry in streamed.rows(row..row + 1)? {
				let entry = entry?;
				*entries.entry((entry.row, entry.column)).or_insert(0.) -= entry.value.re;
			}
		}
		assert!(
			entries.values().all(|difference| difference.abs() < 1e-12),
			"{request:?} operator"
		);
	}
	Ok(())
}

#[test]
fn a_point_at_rest_without_forcing_is_never_lifted() -> Result<(), CfdError> {
	let case = assemble(CaseRequest {
		amplitude: Some(0.),
		..CaseRequest::new(CaseId::Burgers)
	})?;
	// Nothing could be built within these limits.
	let limits = LiftLimits {
		max_dimension: 1,
		max_entries: 1,
		..LiftLimits::default()
	};
	for request in [
		carleman(),
		LiftRequest {
			certify_carleman: true,
			..carleman()
		},
		LiftRequest {
			carleman_scale: Some(1.),
			..carleman()
		},
	] {
		let LiftOutcome::ExactZero(zero) = request.admit()?.lift(&case, &grid(0.1)?, limits)?
		else {
			panic!("a lifted zero");
		};
		assert_eq!(zero.physical_dimension, 8);
		assert_eq!(zero.evidence.scaling.scale, None);
	}
	Ok(())
}

#[test]
fn lifting_rejects_a_foreign_centre_and_a_lift_beyond_its_limits() -> Result<(), CfdError> {
	let case = smoke()?;
	for kind in LiftKind::ALL {
		let foreign = LiftRequest {
			center: Some(vec![0.1; 4]),
			..LiftRequest::new(kind)
		};
		let small = LiftLimits {
			max_dimension: 124,
			..LiftLimits::default()
		};
		for (request, limits, reason) in [
			(foreign, LiftLimits::default(), "center"),
			(LiftRequest::new(kind), small, "dimension"),
		] {
			let outcome = request.admit()?.lift(&case, &grid(0.01)?, limits);
			assert!(
				outcome.is_err_and(|error| error.to_string().contains(reason)),
				"{kind} {reason}"
			);
		}
	}
	Ok(())
}

/// Read a history that holds the lift's initial state at its last node.
fn initial_readout(lift: &Lift<'_>) -> Result<LiftReadout, CfdError> {
	let node = lift.layout().final_node();
	lift.read(ReadoutTime::Node(node), &initial_history(lift, node)?)
}
fn expectations(readout: LiftReadout) -> EnsembleReadout {
	match readout {
		LiftReadout::Ensemble(readout) => readout,
		LiftReadout::Moments(_) => panic!("a KvN lift recovered moments"),
	}
}
fn recovery(readout: LiftReadout) -> MomentReadout {
	match readout {
		LiftReadout::Moments(readout) => readout,
		LiftReadout::Ensemble(_) => panic!("a Carleman lift took an ensemble expectation"),
	}
}
fn ensemble_error(error: LiftedError) -> EnsembleError {
	match error {
		LiftedError::Ensemble(error) => error,
		LiftedError::Moments(_) => panic!("a KvN lift compared recovered moments"),
	}
}
fn moment_error(error: LiftedError) -> MomentError {
	match error {
		LiftedError::Moments(error) => error,
		LiftedError::Ensemble(_) => panic!("a Carleman lift compared an ensemble expectation"),
	}
}
fn as_carleman<'a>(lift: &'a Lift<'_>) -> &'a CarlemanLift<'a> {
	match lift.adapter() {
		LiftAdapter::Carleman(lift) => lift,
		LiftAdapter::Kvn(_) => panic!("a KvN lift"),
	}
}

#[test]
fn both_lifts_keep_every_coordinate_of_every_kind_of_case() -> Result<(), CfdError> {
	for (request, coordinates) in [
		(CaseRequest::new(CaseId::Smoke), 5),
		(
			CaseRequest {
				cells: Some(2),
				..CaseRequest::new(CaseId::Burgers)
			},
			4,
		),
		// Six coordinates of the field, and six of its auxiliary field.
		(
			CaseRequest {
				cells: Some(2),
				..CaseRequest::new(CaseId::Kdv)
			},
			12,
		),
		(
			CaseRequest {
				order: Some(2),
				..CaseRequest::new(CaseId::Tgv2d)
			},
			10,
		),
	] {
		let case = assemble(request)?;
		let coarse = LiftRequest {
			configuration_cells: Some(1),
			..kvn()
		};
		let lift_kvn = lift(&coarse, &case, &grid(0.01)?)?;
		assert_eq!(lift_kvn.dimension(), 1 << coordinates);
		let readout = expectations(initial_readout(&lift_kvn)?);
		assert_eq!(readout.coordinate_means.len(), coordinates);
		assert_eq!(readout.coordinate_variances.len(), coordinates);
		let linear = LiftRequest {
			carleman_order: Some(1),
			..carleman()
		};
		let lift_carleman = lift(&linear, &case, &grid(0.01)?)?;
		assert_eq!(lift_carleman.dimension(), coordinates);
		let readout = recovery(initial_readout(&lift_carleman)?);
		close("point", &readout.coordinates, case.initial_state(), 1e-15);
		for evidence in [lift_kvn.evidence(), lift_carleman.evidence()] {
			assert_eq!(evidence.physical_dimension, coordinates);
			assert!(evidence.all_independent_coordinates_retained);
		}
	}
	Ok(())
}

#[test]
fn a_kvn_lift_starts_from_its_ensembles_own_moments() -> Result<(), CfdError> {
	let case = smoke()?;
	let lift = lift(&sampled(LiftKind::Kvn), &case, &grid(0.01)?)?;
	let readout = expectations(initial_readout(&lift)?);
	for axis in 0..5 {
		let mean = expectation(CENTER, |x| x[axis]);
		let variance = expectation(CENTER, |x| (x[axis] - mean).powi(2));
		assert!((readout.coordinate_means[axis] - mean).abs() < 1e-15);
		assert!((readout.coordinate_variances[axis] - variance).abs() < 1e-15);
	}
	let energy = expectation(CENTER, |x| 0.5 * x.iter().map(|x| x * x).sum::<f64>());
	assert!((readout.mean_energy - energy).abs() < 1e-15);
	assert!((readout.probability - 1.).abs() < 1e-14);
	// One cell on each axis is an outermost cell.
	assert!((readout.boundary_probability - 1.).abs() < 1e-14);
	let AdapterEvidence::Kvn(evidence) = &lift.evidence().adapter else {
		panic!("Carleman evidence");
	};
	assert_eq!(evidence.configuration_dimension, 243);
	assert_eq!(evidence.configuration_bounds, (-0.2, 0.2));
	assert_eq!(
		(evidence.configuration_cells, evidence.configuration_order),
		(1, 2)
	);
	close(
		"evidence",
		&evidence.initial_observables.coordinate_means,
		&readout.coordinate_means,
		1e-15,
	);
	Ok(())
}

#[test]
fn a_carleman_lift_recovers_its_initial_first_and_second_moments() -> Result<(), CfdError> {
	let case = smoke()?;
	let point = LiftRequest {
		center: Some(CENTER.to_vec()),
		carleman_order: Some(2),
		..carleman()
	};
	let squares = CENTER.map(|x| x * x);
	let symmetric = LiftRequest {
		center: Some(vec![0.; 5]),
		..sampled(LiftKind::Carleman)
	};
	let moments = |center: [f64; 5], power| {
		[0, 1, 2, 3, 4].map(|axis: usize| expectation(center, |x| x[axis].powi(power)))
	};
	for (name, request, first, second) in [
		("point", point, CENTER, squares),
		(
			"sampled",
			sampled(LiftKind::Carleman),
			moments(CENTER, 1),
			moments(CENTER, 2),
		),
		// Every sample has its opposite, so only the first moments cancel.
		("symmetric", symmetric, [0.; 5], moments([0.; 5], 2)),
	] {
		let lift = lift(&request, &case, &grid(0.01)?)?;
		let readout = recovery(initial_readout(&lift)?);
		close(name, &readout.coordinates, &first, 1e-15);
		close(
			name,
			&readout.second_moments.clone().unwrap_or_default(),
			&second,
			1e-15,
		);
		assert!(second.iter().all(|&moment| moment > 0.));
		let energy = 0.5 * first.iter().map(|x| x * x).sum::<f64>();
		assert!((readout.energy - energy).abs() < 1e-15);
		let AdapterEvidence::Carleman(evidence) = &lift.evidence().adapter else {
			panic!("KvN evidence");
		};
		let initial = &evidence.initial_moments;
		close(name, &initial.coordinates, &readout.coordinates, 1e-16);
		assert!(initial.coordinate_error < 1e-15);
		assert!(
			initial
				.second_moment_error
				.is_some_and(|error| error < 1e-15)
		);
	}
	Ok(())
}

#[test]
fn two_opposite_states_keep_their_second_and_cross_moments() -> Result<(), CfdError> {
	let case = smoke()?;
	let state = |value: f64| LiftRequest {
		center: Some(vec![value; 5]),
		carleman_order: Some(2),
		carleman_scale: Some(1.),
		..carleman()
	};
	let positive = lift(&state(0.2), &case, &grid(0.01)?)?;
	let negative = lift(&state(-0.2), &case, &grid(0.01)?)?;
	let node = positive.layout().final_node();
	// A lift is linear in the ensemble's probabilities, so half of each state is a mixture.
	let mixture: Vec<_> = initial_history(&positive, node)?
		.iter()
		.zip(initial_history(&negative, node)?)
		.map(|(a, b)| 0.5 * (a + b))
		.collect();
	let readout = recovery(positive.read(ReadoutTime::Node(node), &mixture)?);
	close("means", &readout.coordinates, &[0.; 5], 1e-15);
	close(
		"squares",
		&readout.second_moments.unwrap_or_default(),
		&[0.04; 5],
		1e-15,
	);
	// The first two coordinates' product follows the five coordinates and the first square.
	let cross = node.values(&mixture)?[6].re;
	assert!((cross - 0.04 * 2_f64.sqrt()).abs() < 1e-15);
	Ok(())
}

fn steps(horizon: f64, steps: u32) -> ReferenceRequest {
	ReferenceRequest {
		dt: horizon / f64::from(steps),
		steps,
		max_work: ReferenceRequest::DEFAULT_MAX_WORK,
	}
}

#[test]
fn a_carleman_lifted_reference_converges_with_the_order() -> Result<(), CfdError> {
	let case = assemble(CaseRequest::new(CaseId::Burgers))?;
	let mut previous = f64::INFINITY;
	for order in 1..=3 {
		let request = LiftRequest {
			carleman_order: Some(order),
			..carleman()
		};
		let lift = lift(&request, &case, &grid(0.01)?)?;
		let reference = lift.lifted_reference(steps(0.01, 10))?;
		assert_eq!(
			reference.classical.coordinate_means,
			case.reference(steps(0.01, 10))?.final_state
		);
		assert_eq!(reference.classical.trajectories, 1);
		let recovered = recovery(reference.lifted);
		assert_eq!(recovered.second_moments.is_some(), order > 1);
		let error = moment_error(reference.error);
		assert!(
			error.coordinates < previous / 100.,
			"order {order}: {} after {previous}",
			error.coordinates
		);
		let energy = recovered.energy - reference.classical.energy_of_means;
		assert!((error.energy - energy.abs()).abs() < 1e-15);
		previous = error.coordinates;
	}
	assert!(previous < 1e-14);
	Ok(())
}

#[test]
fn a_kvn_lifted_reference_tracks_its_ensembles_trajectories() -> Result<(), CfdError> {
	let case = smoke()?;
	let lift = lift(&sampled(LiftKind::Kvn), &case, &grid(0.01)?)?;
	let reference = lift.lifted_reference(steps(0.01, 4))?;
	// Integrate every sample by itself.
	let mut means = [0.; 5];
	let mut energy = 0.;
	for (probability, state) in samples(CENTER) {
		let end = case.model().integrate(&state, 0.0025, 4, usize::MAX)?;
		for (mean, value) in means.iter_mut().zip(&end) {
			*mean += probability * value;
		}
		energy += probability * case.model().energy(&end)?;
	}
	let classical = &reference.classical;
	assert_eq!(classical.trajectories, 243);
	close("means", &classical.coordinate_means, &means, 1e-14);
	assert!((classical.mean_energy - energy).abs() < 1e-14);
	assert!(classical.energy_of_means < classical.mean_energy);
	let moved = (0..5).fold(0_f64, |norm, axis| {
		norm.hypot(means[axis] - expectation(CENTER, |x| x[axis]))
	});
	let error = ensemble_error(reference.error);
	// The one-cell grid leaves an error of 0.2163 of the distance moved. The bound adds 5%.
	let share = error.coordinate_means / moved;
	assert!(share < 1.05 * 0.2163, "{share} of the distance moved");
	let lifted = expectations(reference.lifted);
	assert!((lifted.probability - 1.).abs() < 1e-12);
	assert!((error.mean_energy - (lifted.mean_energy - energy).abs()).abs() < 1e-15);
	Ok(())
}

#[test]
fn a_lifted_reference_names_each_lifts_errors_apart() -> Result<(), CfdError> {
	let case = smoke()?;
	let fields = |kind| {
		let reference =
			lift(&sampled(kind), &case, &grid(0.01)?)?.lifted_reference(steps(0.01, 4))?;
		let written = serde_json::to_value(&reference).unwrap_or_else(|error| panic!("{error}"));
		let fields = written["error"]
			.as_object()
			.expect("an error object")
			.clone();
		Ok::<_, CfdError>(fields)
	};
	let (ensemble, moments) = (fields(LiftKind::Kvn)?, fields(LiftKind::Carleman)?);
	assert_eq!(ensemble["readout"], "ensemble");
	assert_eq!(moments["readout"], "moments");
	let shared: Vec<_> = ensemble
		.keys()
		.filter(|&key| key != "readout" && moments.contains_key(key))
		.collect();
	assert!(shared.is_empty(), "{shared:?}");
	Ok(())
}

#[test]
fn a_lifted_reference_ends_at_the_horizon_within_its_work() -> Result<(), CfdError> {
	let case = burgers()?;
	let lift = lift(&carleman(), &case, &grid(0.01)?)?;
	for request in [
		steps(0.02, 10),
		steps(0.005, 10),
		ReferenceRequest {
			max_work: 1,
			..steps(0.01, 10)
		},
		ReferenceRequest {
			dt: f64::NAN,
			..steps(0.01, 10)
		},
	] {
		assert!(lift.lifted_reference(request).is_err(), "{request:?}");
	}
	Ok(())
}

#[test]
fn the_two_readouts_keep_their_own_kind_and_status() -> Result<(), CfdError> {
	let case = smoke()?;
	let expectation = initial_readout(&lift(&sampled(LiftKind::Kvn), &case, &grid(0.01)?)?)?;
	let moments = initial_readout(&lift(&sampled(LiftKind::Carleman), &case, &grid(0.01)?)?)?;
	let json = |readout: &LiftReadout| {
		serde_json::to_value(readout).unwrap_or_else(|error| panic!("{error}"))
	};
	let (ensemble, recovered) = (json(&expectation), json(&moments));
	assert_eq!(ensemble["readout"], "ensemble");
	assert_eq!(recovered["readout"], "moments");
	assert_eq!(recovered["truncation"]["accuracy_established"], false);
	assert!(ensemble.get("truncation").is_none());
	for shared in ["coordinates", "energy"] {
		assert!(ensemble.get(shared).is_none(), "{shared}");
	}
	let truncation = recovery(moments).truncation;
	assert!(!truncation.accuracy_established());
	assert!(!truncation.certified());
	assert_eq!(truncation.certified_error_bound(), None);
	Ok(())
}

#[test]
fn a_readout_interpolates_amplitudes_within_its_own_layout() -> Result<(), CfdError> {
	let case = smoke()?;
	for kind in LiftKind::ALL {
		let lift = lift(&sampled(kind), &case, &grid(0.01)?)?;
		let layout = lift.layout();
		// Half of the second slab's right node, and half of a zero left node.
		let history = initial_history(&lift, layout.final_node())?;
		let half = lift.read(
			ReadoutTime::Interpolated(layout.interpolation(1, 0.5)?),
			&history,
		)?;
		match (half, initial_readout(&lift)?) {
			(LiftReadout::Ensemble(half), LiftReadout::Ensemble(whole)) => {
				assert_eq!(half.time, 0.0075);
				assert!((half.probability - 0.25 * whole.probability).abs() < 1e-15);
				close(
					"means",
					&half.coordinate_means,
					&whole.coordinate_means,
					1e-15,
				);
			}
			(LiftReadout::Moments(half), LiftReadout::Moments(whole)) => {
				let halved: Vec<_> = whole.coordinates.iter().map(|x| 0.5 * x).collect();
				close("coordinates", &half.coordinates, &halved, 1e-15);
			}
			_ => panic!("two kinds of readout from one lift"),
		}
		let foreign = |order| {
			let grid = TemporalGrid::new(0.01, 2, order)?;
			let request = LiftRequest {
				configuration_cells: Some(1),
				configuration_order: Some(if order == TemporalOrder::Dg1 { 1 } else { 2 }),
				..sampled(kind)
			};
			Ok::<_, CfdError>(self::lift(&request, &case, &grid)?.layout())
		};
		let foreign = foreign(TemporalOrder::Dg2)?;
		for time in [
			ReadoutTime::Node(foreign.final_node()),
			ReadoutTime::Interpolated(foreign.interpolation(1, 0.5)?),
		] {
			let other = vec![Complex64::new(1., 0.); foreign.dimension()];
			assert!(lift.read(time, &history).is_err());
			assert!(lift.read(time, &other).is_err());
		}
		assert!(
			lift.read(ReadoutTime::Node(layout.final_node()), &history[1..])
				.is_err()
		);
	}
	Ok(())
}

#[test]
fn a_certificate_is_admitted_where_every_mode_contracts() -> Result<(), CfdError> {
	let mut request = LiftRequest {
		carleman_order: Some(2),
		certify_carleman: true,
		..carleman()
	};
	// A periodic flow keeps its mean velocity.
	let periodic = smoke()?;
	let refused = request
		.admit()?
		.lift(&periodic, &grid(0.01)?, LiftLimits::default());
	assert!(refused.is_err_and(|error| error.to_string().contains("logarithmic contraction")));
	// One cell of Burgers loses everything through its fixed ends.
	let case = assemble(CaseRequest {
		cells: Some(1),
		..CaseRequest::new(CaseId::Burgers)
	})?;
	request.center = Some(vec![0.1, -0.2]);
	let lift = lift(&request, &case, &grid(0.01)?)?;
	let AdapterEvidence::Carleman(evidence) = &lift.evidence().adapter else {
		panic!("KvN evidence");
	};
	assert_eq!(evidence.scale_source, ScaleSource::Certified);
	let certificate = evidence
		.certificate
		.as_ref()
		.ok_or(CfdError::Assembly("no certificate"))?;
	assert_eq!(evidence.carleman_scale, certificate.scale());
	assert_eq!(evidence.scaling.scale, Some(certificate.scale()));
	let reference = lift.lifted_reference(steps(0.01, 10))?;
	let error = moment_error(reference.error).coordinates;
	let truncation = recovery(reference.lifted).truncation;
	assert!(truncation.certified());
	assert!(!truncation.accuracy_established());
	assert!(error > 0.);
	assert!(
		truncation
			.certified_error_bound()
			.is_some_and(|bound| error < bound)
	);
	Ok(())
}

#[test]
fn a_carleman_scale_comes_from_its_ensemble_unless_it_is_requested() -> Result<(), CfdError> {
	let case = smoke()?;
	let norm = |state: &[f64]| state.iter().fold(0_f64, |norm, x| norm.hypot(*x));
	let farthest = samples(CENTER)
		.iter()
		.map(|(_, state)| norm(state))
		.fold(0., f64::max);
	let point = LiftRequest {
		center: Some(CENTER.to_vec()),
		..carleman()
	};
	let requested = LiftRequest {
		carleman_scale: Some(0.7),
		..sampled(LiftKind::Carleman)
	};
	for (request, scale, source) in [
		(point, 2. * norm(&CENTER), "experimental"),
		(sampled(LiftKind::Carleman), 2. * farthest, "experimental"),
		(requested, 0.7, "requested"),
	] {
		let lift = lift(&request, &case, &grid(0.01)?)?;
		assert!((as_carleman(&lift).scale() - scale).abs() < 1e-15);
		let evidence = serde_json::to_value(lift.evidence())
			.map_err(|_| CfdError::Assembly("evidence serialization"))?;
		assert_eq!(evidence["kind"], "carleman");
		assert_eq!(evidence["scale_source"], source);
		assert_eq!(evidence["carleman_scale"], as_carleman(&lift).scale());
		assert_eq!(evidence["certificate"], serde_json::Value::Null);
		assert!(evidence["coefficients"]["quadratic_norm_upper"].is_number());
		assert!(evidence["polynomial"]["independent_probe_max_error"].is_number());
		assert_eq!(
			evidence["initial_ensemble"]["kind"],
			request
				.admit()?
				.request()
				.ensemble
				.map_or("", EnsembleKind::name)
		);
	}
	Ok(())
}

#[test]
fn a_lifted_points_identity_follows_its_state_scale_and_order() -> Result<(), CfdError> {
	let case = burgers()?;
	let at = |order, scale, state: &[f64]| LiftRequest {
		center: Some(state.to_vec()),
		carleman_order: Some(order),
		carleman_scale: Some(scale),
		..carleman()
	};
	let state = case.initial_state();
	let identity = |request: &LiftRequest| {
		Ok::<_, CfdError>(lift(request, &case, &grid(0.01)?)?.initial().identity())
	};
	let mut other = state.to_vec();
	other[0] += 1e-9;
	let same = identity(&at(2, 0.1, state))?;
	assert_eq!(identity(&at(2, 0.1, state))?, same);
	for request in [at(2, 0.1, &other), at(2, 0.2, state), at(3, 0.1, state)] {
		assert_ne!(identity(&request)?, same, "{request:?}");
	}
	Ok(())
}

#[test]
fn a_lifted_ensemble_costs_its_axes_and_not_its_grid() -> Result<(), CfdError> {
	let case = smoke()?;
	let work = |cells| {
		let request = LiftRequest {
			configuration_cells: Some(cells),
			..sampled(LiftKind::Carleman)
		};
		let lift = lift(&request, &case, &grid(0.01)?)?;
		Ok::<_, CfdError>((lift.initial().costs().query_work, lift.initial().identity()))
	};
	let (one, two, four) = (work(1)?, work(2)?, work(4)?);
	// Three more nodes on each of five axes, at eight operations each, and then six more. The
	// grid itself grows by a factor of 32 each time.
	assert_eq!(two.0 - one.0, 8 * 5 * 3);
	assert_eq!(four.0 - two.0, 8 * 5 * 6);
	assert_ne!(one.1, two.1);
	Ok(())
}

#[test]
fn degree_one_observables_select_the_physical_coordinates() -> Result<(), CfdError> {
	let case = smoke()?;
	let request = LiftRequest {
		center: Some(CENTER.to_vec()),
		carleman_order: Some(2),
		..carleman()
	};
	let lift = lift(&request, &case, &grid(0.01)?)?;
	let (layout, scale) = (as_carleman(&lift).layout(), as_carleman(&lift).scale());
	let state = (0..lift.dimension())
		.map(|row| lift.initial().amplitude(row))
		.collect::<Result<Vec<_>, _>>()?;
	let reduce = |observable: &CarlemanDegreeOne, value: fn(Complex64) -> f64| {
		assert_eq!(observable.dimension(), lift.dimension());
		assert!(observable.selection_work() <= observable.costs().query_work);
		assert!(observable.value(lift.dimension()).is_err());
		let mut sum = 0.;
		let mut selected = 0.;
		for (row, &amplitude) in state.iter().enumerate() {
			let weight = observable.value(row)?;
			assert_eq!(weight.is_some(), row < 5, "row {row}");
			if let Some(weight) = weight {
				assert!(observable.range().contains(weight));
				sum += weight * value(amplitude);
				selected += value(amplitude);
			}
		}
		Ok::<_, CfdError>((sum, selected))
	};
	let linear: fn(Complex64) -> f64 = |z| z.re;
	let born: fn(Complex64) -> f64 = |z| z.norm_sqr();
	let mut identities = Vec::new();
	for (axis, x) in CENTER.into_iter().enumerate() {
		let coordinate = as_carleman(&lift).degree_one(axis)?;
		assert!((reduce(&coordinate, linear)?.0 - x).abs() < 1e-16);
		assert_eq!(
			coordinate.identity(),
			CarlemanDegreeOne::coordinate(layout, scale, axis)?.identity()
		);
		let indicator = CarlemanDegreeOne::indicator(layout, axis)?;
		let (population, selected) = reduce(&indicator, born)?;
		let share = x * x / CENTER.iter().map(|x| x * x).sum::<f64>();
		assert!((population / selected - share).abs() < 1e-15);
		identities.extend([coordinate.identity(), indicator.identity()]);
	}
	let sum = CarlemanDegreeOne::sum(layout, scale)?;
	assert!((reduce(&sum, linear)?.0 - CENTER.iter().sum::<f64>()).abs() < 1e-16);
	identities.push(sum.identity());
	for (index, identity) in identities.iter().enumerate() {
		assert!(!identities[..index].contains(identity));
	}
	assert!(CarlemanDegreeOne::indicator(layout, 5).is_err());
	assert!(CarlemanDegreeOne::coordinate(layout, 0., 0).is_err());
	assert!(CarlemanDegreeOne::sum(layout, f64::NAN).is_err());
	Ok(())
}

#[test]
fn a_lifted_history_counts_its_circuit_within_a_work_budget() -> Result<(), CfdError> {
	let case = smoke()?;
	let request = LiftRequest {
		configuration_cells: Some(1),
		..kvn()
	};
	let grid = TemporalGrid::new(0.001, 1, TemporalOrder::Dg1)?;
	let lift = lift(&request, &case, &grid)?;
	assert_eq!(lift.dimension(), 32);
	let history = lift.stored_history(SparseLimits::default())?;
	let count = |max_count_work| {
		let limits = ConstructedResourceLimits {
			max_count_work,
			..ConstructedResourceLimits::default()
		};
		constructed_history_resources(&history, limits, None, None)
	};
	let counted = count(ConstructedResourceLimits::default().max_count_work)?;
	assert_eq!(counted.status, "constructed-resources-counted");
	let encoding = counted.encoding.ok_or(CfdError::Assembly("no encoding"))?;
	assert!(encoding.descriptor.auxiliary_qubits_including_signal < 16);
	assert_eq!(encoding.count.rejection, None);
	let partial = count(0)?;
	assert_eq!(partial.status, "constructed-resources-partial");
	let encoding = partial.encoding.ok_or(CfdError::Assembly("no encoding"))?;
	assert!(encoding.count.rejection.is_some());
	assert!(encoding.descriptor.normalization > 0.);
	Ok(())
}

#[test]
fn an_initial_ensemble_is_available_without_lifting_the_case() -> Result<(), CfdError> {
	let case = smoke()?;
	for request in [
		kvn(),
		carleman(),
		sampled(LiftKind::Kvn),
		sampled(LiftKind::Carleman),
	] {
		let ensemble = request
			.admit()?
			.initial_ensemble(&case, LiftLimits::default())?;
		let lift = lift(
			&request,
			&case,
			&TemporalGrid::new(0.001, 1, TemporalOrder::Dg1)?,
		)?;
		assert_eq!(ensemble.kind(), lift.ensemble().kind());
		assert_eq!(ensemble.identity(), lift.ensemble().identity());
	}
	Ok(())
}
