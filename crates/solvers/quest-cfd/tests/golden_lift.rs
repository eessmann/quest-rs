//! Numbers recorded from the separate comparison paths each lift had before they shared one.
//!
//! The recorded decimals are the only reference: they pin what a lift's classical integration,
//! its paired history rows and its declared query costs were. Burgers and the regularization
//! use transcendental functions, so the comparisons allow a few units of roundoff.
#![allow(
	clippy::arithmetic_side_effects,
	clippy::panic_in_result_fn,
	clippy::unreadable_literal,
	reason = "Comparison against recorded decimals on small fixed lifts"
)]
use quest_cfd::{
	CfdError,
	cases::{Case, CaseId, CaseRequest, ReferenceRequest},
	histories::paired_history::{
		PairedHistoryLimits, PairedHistoryRequest, PairedObservation, run_paired_history_row,
	},
	histories::temporal_layout::{TemporalGrid, TemporalOrder},
	lift::{
		AdapterEvidence, Lift, LiftKind, LiftLimits, LiftOutcome, LiftReadout, LiftRequest,
		LiftedError, LiftedReference,
	},
};

fn assert_close(name: &str, actual: &[f64], golden: &[f64], tolerance: f64) {
	assert!(
		actual.len() == golden.len()
			&& actual
				.iter()
				.zip(golden)
				.all(|(a, b)| (a - b).abs() <= tolerance),
		"{name}: {actual:?}"
	);
}
fn case(id: CaseId, cells: Option<u32>) -> Result<Case, CfdError> {
	CaseRequest {
		cells,
		..CaseRequest::new(id)
	}
	.admit()?
	.assemble()
}

fn lifted<'case>(
	request: &LiftRequest,
	case: &'case Case,
	horizon: f64,
) -> Result<Lift<'case>, CfdError> {
	let grid = TemporalGrid::new(horizon, 1, TemporalOrder::Dg1)?;
	match request.admit()?.lift(case, &grid, LiftLimits::default())? {
		LiftOutcome::Lifted(lift) => Ok(lift),
		LiftOutcome::ExactZero(_) => Err(CfdError::Assembly("a nonzero lift")),
	}
}
fn reference(lift: &Lift<'_>, dt: f64, steps: u32) -> Result<LiftedReference, CfdError> {
	lift.lifted_reference(ReferenceRequest {
		dt,
		steps,
		max_work: ReferenceRequest::DEFAULT_MAX_WORK,
	})
}

#[test]
fn the_kvn_lifted_reference_keeps_its_recorded_expectations() -> Result<(), CfdError> {
	let case = case(CaseId::Smoke, None)?;
	let lift = lifted(&LiftRequest::new(LiftKind::Kvn), &case, 0.001)?;
	let report = reference(&lift, 0.00025, 4)?;
	let (LiftReadout::Ensemble(lifted), LiftedError::Ensemble(error)) =
		(report.lifted, report.error)
	else {
		return Err(CfdError::Assembly("a KvN readout"));
	};
	assert_close(
		"lifted means",
		&lifted.coordinate_means,
		&KVN_LIFTED_MEANS,
		1e-13,
	);
	assert_close(
		"classical means",
		&report.classical.coordinate_means,
		&KVN_CLASSICAL_MEANS,
		1e-13,
	);
	assert_close(
		"lifted energy, classical energy, coordinate error, energy error",
		&[
			lifted.mean_energy,
			report.classical.mean_energy,
			error.coordinate_means,
			error.mean_energy,
		],
		&KVN_ENERGIES_AND_ERRORS,
		1e-13,
	);
	Ok(())
}

#[test]
fn the_carleman_lifted_reference_keeps_its_recorded_recovery() -> Result<(), CfdError> {
	let case = case(CaseId::Burgers, None)?;
	for (order, golden) in (1..).zip(CARLEMAN_RECOVERED) {
		let request = LiftRequest {
			carleman_order: Some(order),
			..LiftRequest::new(LiftKind::Carleman)
		};
		let lift = lifted(&request, &case, 0.01)?;
		let AdapterEvidence::Carleman(evidence) = &lift.evidence().adapter else {
			return Err(CfdError::Assembly("Carleman evidence"));
		};
		assert_close(
			"scale",
			&[evidence.carleman_scale],
			&[CARLEMAN_SCALE],
			1e-15,
		);
		let report = reference(&lift, 0.001, 10)?;
		assert_close(
			"classical",
			&report.classical.coordinate_means,
			&CARLEMAN_CLASSICAL,
			1e-14,
		);
		let LiftReadout::Moments(recovered) = report.lifted else {
			return Err(CfdError::Assembly("a Carleman readout"));
		};
		assert_close(
			&format!("order {order}"),
			&recovered.coordinates,
			&golden,
			1e-14,
		);
	}
	Ok(())
}

/// Every coordinate's expectation, then the energy's: half the second moments' sum where a lift
/// recovers moments.
fn means_and_energy(observation: &PairedObservation) -> Result<Vec<f64>, CfdError> {
	let (means, energy) = match observation {
		PairedObservation::Classical(reference) => {
			(&reference.coordinate_means, reference.mean_energy)
		}
		PairedObservation::History {
			readout: LiftReadout::Ensemble(ensemble),
			..
		} => (&ensemble.coordinate_means, ensemble.mean_energy),
		PairedObservation::History {
			readout: LiftReadout::Moments(moments),
			..
		} => {
			let squares = moments
				.second_moments
				.as_ref()
				.ok_or(CfdError::Assembly("second moments"))?;
			(&moments.coordinates, 0.5 * squares.iter().sum::<f64>())
		}
	};
	Ok(means.iter().copied().chain([energy]).collect())
}
#[test]
fn paired_rows_keep_their_recorded_means_and_energies() -> Result<(), CfdError> {
	for (lift, carleman_order, golden) in [
		(LiftKind::Kvn, None, PAIRED_KVN),
		(LiftKind::Carleman, Some(2), PAIRED_CARLEMAN_2),
		(LiftKind::Carleman, Some(3), PAIRED_CARLEMAN_3),
	] {
		let row = run_paired_history_row(
			PairedHistoryRequest::History {
				lift,
				carleman_order,
				slabs: 1,
				temporal_order: 1,
			},
			PairedHistoryLimits::default(),
		)?;
		assert_eq!(row.observations.len(), golden.len());
		for (observation, golden) in row.observations.iter().zip(golden) {
			let actual = means_and_energy(observation)?;
			assert_close(
				&format!("{lift} {carleman_order:?}"),
				&actual,
				&golden,
				1e-12,
			);
		}
	}
	Ok(())
}

#[test]
#[ignore = "243 trajectories of 640 steps take over a minute without optimization; run in release"]
fn the_paired_classical_row_keeps_its_recorded_means_and_energies() -> Result<(), CfdError> {
	let row = run_paired_history_row(
		PairedHistoryRequest::EnsembleReference { steps: 256 },
		PairedHistoryLimits::default(),
	)?;
	assert_eq!(row.observations.len(), PAIRED_CLASSICAL.len());
	for (observation, golden) in row.observations.iter().zip(PAIRED_CLASSICAL) {
		assert_close(
			"classical row",
			&means_and_energy(observation)?,
			&golden,
			1e-13,
		);
	}
	Ok(())
}

/// What the distributed history example declared by hand for one lifted point.
#[test]
fn a_lifted_point_keeps_its_recorded_query_costs() -> Result<(), CfdError> {
	let case = case(CaseId::Burgers, Some(2))?;
	for (order, golden) in (1..).zip(POINT_QUERY_BYTES_AND_WORK) {
		let request = LiftRequest {
			carleman_order: Some(order),
			carleman_scale: Some(0.1),
			..LiftRequest::new(LiftKind::Carleman)
		};
		let costs = lifted(&request, &case, 0.01)?.initial().costs();
		assert_eq!(
			(costs.query_bytes, costs.query_work),
			golden,
			"order {order}"
		);
	}
	Ok(())
}

const KVN_LIFTED_MEANS: [f64; 5] = [
	0.06444435830170972,
	-0.03699286831555745,
	0.02405066030850017,
	0.041910942815827516,
	-0.012646921641198185,
];
const KVN_CLASSICAL_MEANS: [f64; 5] = [
	0.0644443583017098,
	-0.03720955688347768,
	0.02405066030850018,
	0.042136069395476525,
	-0.012863605123231599,
];
const KVN_ENERGIES_AND_ERRORS: [f64; 4] = [
	0.09131424519255665,
	0.09162381007360296,
	0.0003802468194711216,
	0.00030956488104630364,
];
const CARLEMAN_SCALE: f64 = 0.008886099114058446;
const CARLEMAN_CLASSICAL: [f64; 8] = [
	-7.188505415747049e-8,
	0.0015452904638452907,
	0.0015453223338456486,
	0.0022006255478083073,
	0.0022008111366494964,
	0.001567113410146926,
	0.0015671506462769194,
	7.39085749518124e-8,
];
/// One row per lift order, from one.
const CARLEMAN_RECOVERED: [[f64; 8]; 3] = [
	[
		0.0,
		0.0015454608346321783,
		0.0015454608346321783,
		0.0022007205264679324,
		0.0022007205264679324,
		0.00156697671727138,
		0.00156697671727138,
		1.6948131340835698e-19,
	],
	[
		-7.189565806897996e-8,
		0.0015452904512687873,
		0.0015453223331650784,
		0.0022006255731317676,
		0.0022008111623674415,
		0.0015671134104120945,
		0.001567150633790924,
		7.389756586139028e-8,
	],
	[
		-7.188505303586116e-8,
		0.0015452904638453217,
		0.0015453223338429535,
		0.002200625547806007,
		0.002200811136651663,
		0.0015671134101497147,
		0.0015671506462769731,
		7.390857379334734e-8,
	],
];
/// Coordinate means, then the mean energy, at a quarter of the horizon and at its end.
const PAIRED_KVN: [[f64; 6]; 2] = [
	[
		0.007626278593771445,
		-0.005662012801274303,
		0.0037912104307578375,
		0.00950888203035534,
		-0.0018672168053163617,
		0.026621123534507414,
	],
	[
		0.00762627859377145,
		-0.005548402217664468,
		0.003791210430757829,
		0.009317017861940573,
		-0.0017939596024746844,
		0.025778933779116567,
	],
];
const PAIRED_CARLEMAN_2: [[f64; 6]; 2] = [
	[
		0.007626278593771462,
		-0.005667781673466908,
		0.003791210430757831,
		0.009518515025359504,
		-0.001873805862986449,
		0.026646567140673955,
	],
	[
		0.007626278593771462,
		-0.005574245352972601,
		0.003791210430757831,
		0.009359133911853515,
		-0.0018210301753589428,
		0.025958791195293856,
	],
];
const PAIRED_CARLEMAN_3: [[f64; 6]; 2] = [
	[
		0.007626278593771462,
		-0.005667788335727199,
		0.003791210430757831,
		0.00951852620223549,
		-0.0018738058894151501,
		0.02664656685221438,
	],
	[
		0.007626278593771462,
		-0.005574227169538258,
		0.003791210430757831,
		0.009359103376011688,
		-0.0018210301709342144,
		0.025958792046430666,
	],
];
const PAIRED_CLASSICAL: [[f64; 6]; 2] = [
	[
		0.007626278593771458,
		-0.00566865361549849,
		0.0037912104307578306,
		0.009519749598725707,
		-0.0018746156999465081,
		0.026663644416747602,
	],
	[
		0.007626278593771458,
		-0.005574208750203776,
		0.0037912104307578306,
		0.00935909706788428,
		-0.001821009712004343,
		0.02595805278639234,
	],
];
/// Per lift order from one, over four physical coordinates.
const POINT_QUERY_BYTES_AND_WORK: [(usize, usize); 3] = [(680, 672), (680, 1472), (680, 2592)];
