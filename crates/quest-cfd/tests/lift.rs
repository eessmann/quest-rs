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
	reason = "Fixed small lifts, literal expectations and typed readouts"
)]
use quest_cfd::{
	CfdError,
	cases::{CaseId, CaseRequest, HistoryDefaults},
	lift::{EnsembleKind, EstimateAllowances, LiftEstimate, LiftKind, LiftRequest},
};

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
		time_elements: 10,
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
