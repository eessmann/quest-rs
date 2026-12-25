//! Independent contracts for the bounded common-ensemble history comparison.
#![allow(
	clippy::panic_in_result_fn,
	reason = "Independent bounded numerical assertions intentionally fail a test"
)]
use quest_cfd::{
	histories::paired_history::{
		PairedHistoryLimits, PairedHistoryRequest, PairedObservation, run_paired_history_row,
	},
	lift::{LiftKind, LiftReadout},
};

#[test]
fn complete_ensemble_moments_are_not_a_center_trajectory() -> Result<(), Box<dyn std::error::Error>>
{
	let row = run_paired_history_row(
		PairedHistoryRequest::History {
			lift: LiftKind::Carleman,
			carleman_order: Some(2),
			slabs: 1,
			temporal_order: 1,
		},
		PairedHistoryLimits::default(),
	)?;
	assert_eq!(row.physical_dimension, 5);
	assert_eq!(row.history_dimension, Some(40));
	assert_eq!(row.initial.sample_count, 243);
	assert!(row.initial.covariance_trace > 0.01);
	assert!(row.moment_recovery_error.is_some_and(|error| error < 1e-12));
	assert!(row.carleman_scale.is_some_and(|scale| scale > 0.));
	assert_eq!(row.observations.len(), 2);
	for observation in &row.observations {
		assert!(matches!(
			observation,
			PairedObservation::History {
				readout: LiftReadout::Moments(moments),
				..
			} if !moments.truncation.accuracy_established()
		));
	}
	assert!(row.history_relative_residual.is_some_and(|r| r < 1e-10));
	assert!(!row.quantum_execution);
	assert!(!row.convergence_certified);
	Ok(())
}

#[test]
fn fixed_reference_budgets_and_unsupported_rows_reject() {
	let request = PairedHistoryRequest::History {
		lift: LiftKind::Carleman,
		carleman_order: Some(2),
		slabs: 1,
		temporal_order: 1,
	};
	for limits in [
		PairedHistoryLimits {
			max_bytes: 1,
			..Default::default()
		},
		PairedHistoryLimits {
			max_work: 0,
			..Default::default()
		},
	] {
		assert!(run_paired_history_row(request, limits).is_err());
	}
	for (lift, carleman_order, slabs, temporal_order) in [
		(LiftKind::Carleman, Some(1), 1, 1),
		(LiftKind::Carleman, Some(5), 1, 1),
		(LiftKind::Carleman, Some(2), 3, 1),
		(LiftKind::Carleman, Some(2), 2, 2),
		(LiftKind::Carleman, None, 1, 1),
		(LiftKind::Kvn, Some(2), 1, 1),
	] {
		assert!(
			run_paired_history_row(
				PairedHistoryRequest::History {
					lift,
					carleman_order,
					slabs,
					temporal_order,
				},
				PairedHistoryLimits::default(),
			)
			.is_err()
		);
	}
}

#[test]
fn fixed_fixture_rejects_silently_ignored_physics_and_scale() {
	for input in [
		r#"{"History":{"lift":"kvn","slabs":1,"temporal_order":1}}"#,
		r#"{"History":{"lift":"carleman","carleman_order":2,"slabs":1,"temporal_order":1}}"#,
	] {
		assert!(serde_json::from_str::<PairedHistoryRequest>(input).is_ok());
	}
	for input in [
		r#"{"History":{"lift":"kvn","slabs":1,"temporal_order":1,"viscosity":2.0}}"#,
		r#"{"History":{"lift":"kvn","slabs":1,"temporal_order":1,"mesh":4}}"#,
		r#"{"History":{"lift":"carleman","carleman_order":2,"carleman_scale":99.0,"slabs":1,"temporal_order":1}}"#,
		r#"{"EnsembleReference":{"steps":256,"initial_center":[0,0,0,0,0]}}"#,
	] {
		assert!(serde_json::from_str::<PairedHistoryRequest>(input).is_err());
	}
}

#[test]
fn full_kvn_row_charges_diagnostic_and_distinct_assembly_work()
-> Result<(), Box<dyn std::error::Error>> {
	let request = PairedHistoryRequest::History {
		lift: LiftKind::Kvn,
		carleman_order: None,
		slabs: 1,
		temporal_order: 1,
	};
	let row = run_paired_history_row(request, PairedHistoryLimits::default())?;
	assert_eq!(row.physical_dimension, 5);
	assert_eq!(row.history_dimension, Some(486));
	assert!(row.nonlinear_initial_action.is_some_and(|x| x > 1e-12));
	assert!(row.source_query_work > 3_000_000);
	assert_eq!(row.history_assembly_work_allowance, 1_000_000_000);
	assert_eq!(
		(row.carleman_scale, row.moment_recovery_error),
		(None, None)
	);
	for observation in &row.observations {
		assert!(matches!(
			observation,
			PairedObservation::History {
				readout: LiftReadout::Ensemble(_),
				..
			}
		));
	}
	assert!(row.history_relative_residual.is_some_and(|r| r < 1e-10));
	assert!(
		run_paired_history_row(
			request,
			PairedHistoryLimits {
				max_source_work: row
					.source_query_work
					.checked_sub(1)
					.ok_or("positive work")?,
				..Default::default()
			}
		)
		.is_err()
	);
	Ok(())
}
