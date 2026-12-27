use super::super::improvement;
use super::{BRANCH, checked, template};
use crate::{
	BudgetLedger,
	CostLabel::{Exact, Unknown},
	OptimizationLimits, PortableObjective, PortableScore,
	structured::source::Invocation,
};
use googletest::prelude::*;

pub(super) fn finite_storage(
	bound: &crate::BoundRegion,
	independent: &crate::BoundRegion,
) -> Result<()> {
	use std::sync::Arc;
	let first = Arc::new(bound.clone());
	let measure = |next: Arc<crate::BoundRegion>| -> Result<u64> {
		let ledger = BudgetLedger::new(OptimizationLimits::default());
		let admit = |item: &Arc<crate::BoundRegion>| {
			let (work, bytes) = quest_language::quantum::RetainedStorage::origin_walk(item);
			ledger.admit_program(bytes, work, 0, |walk| walk.origin(item))
		};
		let a = admit(&first)?;
		let b = admit(&next)?;
		let both = ledger.usage();
		drop(a);
		drop(b);
		verify_eq!(ledger.usage().retained_bytes, 0)?;
		Ok(both.retained_bytes)
	};
	let cloned = measure(Arc::new(bound.clone()))?;
	verify_gt!(cloned, measure(first.clone())?)?;
	verify_lt!(cloned, measure(Arc::new(independent.clone()))?)
}

pub(super) fn loaded(
	imported: &Invocation,
	loaded: &crate::Program<crate::Executable>,
) -> Result<()> {
	let ledger = BudgetLedger::new(OptimizationLimits::default());
	let path = crate::PortableProvenance::unchanged(crate::OptimizerSnapshot::Structured(
		imported.verified().snapshot(),
	));
	let publication = imported.publication(&path)?.records(
		loaded.artifact_sources(),
		loaded.publication_history(),
		loaded.compilation_evidence(),
		&[],
	)?;
	let lease = publication.admit(&ledger, 0)?;
	verify_eq!(
		publication.score(PortableObjective::ExactReduction, &ledger)?,
		PortableScore::ExactReduction {
			operations: Exact(2),
			dependency_depth: Unknown
		}
	)?;
	drop(lease);
	verify_eq!(ledger.usage().retained_bytes, 0)
}

#[gtest]
fn a_linked_source_stays_live_until_the_last_publication_drops() -> Result<()> {
	use crate::{OptimizerSnapshot::Structured, PortableProvenance};
	let text = " ".repeat(128 * 1024) + BRANCH;
	let cached = template(&text)?;
	let input = cached.bind(&quest_language::ssa::Captures::default(), &[])?;
	let path = PortableProvenance::unchanged(Structured(input.verified().snapshot()));
	let publication = input.publication(&path)?;
	let ledger = BudgetLedger::new(OptimizationLimits::default());
	let first = publication.admit(&ledger, 0)?;
	let rebound = cached.bind(&quest_language::ssa::Captures::default(), &[])?;
	let independent = checked(&text)?;
	let cost = |call: &Invocation| -> Result<u64> {
		let path = PortableProvenance::unchanged(Structured(call.verified().snapshot()));
		let lease = call.publication(&path)?.admit(&ledger, 0)?;
		let retained = ledger.usage().retained_bytes;
		drop(lease);
		Ok(retained)
	};
	verify_ge!(
		cost(&independent)?.checked_sub(cost(&rebound)?).or_fail()?,
		128 * 1024
	)?;
	drop(first);
	let ledger = BudgetLedger::new(OptimizationLimits::default());
	let first = publication.admit(&ledger, 0)?;
	let one = ledger.usage();
	verify_gt!(one.retained_bytes, 128 * 1024)?;
	let second = publication.admit(&ledger, 0)?;
	let two = ledger.usage();
	verify_lt!(
		two.retained_bytes
			.checked_sub(one.retained_bytes)
			.or_fail()?,
		128 * 1024
	)?;
	drop(first);
	verify_eq!(ledger.usage().retained_bytes, one.retained_bytes)?;
	drop(second);
	verify_eq!(ledger.usage().retained_bytes, 0)?;
	verify_eq!(ledger.usage().work, two.work)?;
	for (work, bytes) in [
		(two.work, two.peak_bytes),
		(two.work.checked_sub(1).or_fail()?, two.peak_bytes),
		(two.work, two.peak_bytes.checked_sub(1).or_fail()?),
	] {
		let ledger = BudgetLedger::new(OptimizationLimits::new(work, bytes)?);
		let original = publication.admit(&ledger, 0)?;
		let trial = publication.admit(&ledger, 0);
		if work < two.work {
			verify_true!(matches!(trial, Err(crate::Error::WorkLimit)))?;
		} else if bytes < two.peak_bytes {
			verify_true!(matches!(trial, Err(crate::Error::StorageLimit)))?;
		} else {
			verify_eq!(ledger.usage(), two)?;
			drop(trial?);
		}
		verify_eq!(ledger.usage().retained_bytes, one.retained_bytes)?;
		verify_gt!(ledger.usage().work, one.work)?;
		drop(original);
		verify_eq!(ledger.usage().retained_bytes, 0)?;
	}
	Ok(())
}

#[gtest]
fn specialization_keeps_source_and_admits_the_new_execution_even_before_pruning() -> Result<()> {
	use crate::{OptimizerSnapshot::Structured, PortableProvenance};
	use quest_language::{
		classical::ScalarValue,
		semantic::CompileLimits,
		vm::{ClassicalValue, RunInputs},
	};
	let source = checked(BRANCH)?;
	let mut values = RunInputs::default();
	values.insert("b", ClassicalValue::Scalar(ScalarValue::boolean(false)))?;
	let (edited, record) = source.specialize(&values, true, CompileLimits::default())?;
	verify_ne!(record.input, record.output)?;
	let ledger = BudgetLedger::new(OptimizationLimits::default());
	let original = PortableProvenance::unchanged(Structured(record.input));
	let path = PortableProvenance::unchanged(Structured(record.output));
	let first = source.publication(&original)?.admit(&ledger, 0)?;
	let before = ledger.usage();
	verify_true!(edited.publication(&original).is_err())?;
	let second = edited.publication(&path)?.admit(&ledger, 0)?;
	drop(first);
	let expected_table = edited
		.verified()
		.retained_bytes()
		.checked_sub(edited.verified().capture_bytes())
		.or_fail()?;
	verify_ge!(
		ledger.usage().retained_bytes,
		before
			.retained_bytes
			.checked_add(u64::try_from(expected_table)?)
			.or_fail()?
	)?;
	drop(second);
	verify_eq!(ledger.usage().retained_bytes, 0)
}

#[gtest]
fn immutable_capture_allocations_share_independently_even_when_unreachable() -> Result<()> {
	use quest_language::{
		Angle, KrausChannel, MatrixPolicy, QuantumPayload,
		classical::{FloatWidth, ScalarValue},
		semantic::CompileLimits,
		ssa::{Captures, VerifiedRoutineProgram},
	};
	use std::{collections::BTreeMap, sync::Arc};
	let source = checked(BRANCH)?;
	let policy = MatrixPolicy::default();
	let matrix = crate::BoundGate::X.matrix(policy)?;
	let quantum = |operator: crate::NumericalOperator| -> Result<_> {
		Ok(Arc::new(BTreeMap::from([
			(
				4,
				QuantumPayload::Matrix {
					matrix: operator.clone(),
					control_states: [true, false].into(),
				},
			),
			(
				8,
				QuantumPayload::Channel(KrausChannel::new(vec![operator], 0.0, policy)?),
			),
		])))
	};
	let bank = Captures {
		scalars: [ScalarValue::floating(
			FloatWidth::F64,
			std::f64::consts::FRAC_PI_4,
		)?]
		.into(),
		exact: Arc::new(BTreeMap::from([(0, Angle::pi(1, 4)?)])),
		quantum: quantum(matrix.clone())?,
	};
	let verify = |bank| {
		source
			.verified()
			.program()
			.clone()
			.verify_with_captures(bank, CompileLimits::default())
	};
	let first = verify(bank.clone())?;
	let measure = |second: &VerifiedRoutineProgram| -> Result<u64> {
		let ledger = BudgetLedger::new(OptimizationLimits::default());
		let admit = |owner| {
			let (work, bytes) = quest_language::quantum::RetainedStorage::execution_walk(owner);
			ledger.admit_program(bytes, work, 0, |storage| storage.execution(owner))
		};
		let a = admit(&first)?;
		let one = ledger.usage();
		let b = admit(second)?;
		let both = ledger.usage();
		drop(a);
		verify_eq!(ledger.usage().retained_bytes, one.retained_bytes)?;
		drop(b);
		verify_eq!(ledger.usage().retained_bytes, 0)?;
		Ok(both.retained_bytes)
	};
	// A checked channel imported from a finite origin shares its list of
	// operators even if an equivalent list would use the same matrix.
	let mut builder = crate::QuantumRegionBuilder::new(1, 0)?;
	builder.channel(vec![matrix.clone()], &[builder.qubit(0)?], 0.0)?;
	let origin = Arc::new(builder.finish()?.bind(&[])?);
	let quest_language::quantum::Operation::Channel { channel, .. } =
		&origin.instructions().first().or_fail()?.operation
	else {
		return fail!("expected channel");
	};
	let with_origin = |channel: KrausChannel| -> Result<u64> {
		let bank = Captures {
			quantum: Arc::new(BTreeMap::from([(8, QuantumPayload::Channel(channel))])),
			..bank.clone()
		};
		let owner = verify(bank)?;
		let ledger = BudgetLedger::new(OptimizationLimits::default());
		let (work, bytes) = quest_language::quantum::RetainedStorage::origin_walk(&origin);
		let a = ledger.admit_program(bytes, work, 0, |storage| storage.origin(&origin))?;
		let (work, bytes) = quest_language::quantum::RetainedStorage::execution_walk(&owner);
		let b = ledger.admit_program(bytes, work, 0, |storage| storage.execution(&owner))?;
		let retained = ledger.usage().retained_bytes;
		drop((a, b));
		verify_eq!(ledger.usage().retained_bytes, 0)?;
		Ok(retained)
	};
	verify_lt!(
		with_origin(channel.clone())?,
		with_origin(KrausChannel::new(vec![matrix.clone()], 0.0, policy)?)?
	)?;
	let mut costs = [0_u64; 8];
	for (mask, value) in costs.iter_mut().enumerate() {
		let mut actual = bank.clone();
		if mask & 1 != 0 {
			actual.scalars = bank.scalars.to_vec().into();
		}
		if mask & 2 != 0 {
			actual.exact = Arc::new((*bank.exact).clone());
		}
		if mask & 4 != 0 {
			actual.quantum = quantum(matrix.clone())?;
		}
		*value = measure(&verify(actual)?)?;
	}
	for mask in [1, 2, 4] {
		verify_gt!(costs[mask], costs[0])?;
	}
	for (mask, cost) in costs.iter().enumerate() {
		let extra = [1, 2, 4]
			.into_iter()
			.filter(|bit| mask & bit != 0)
			.map(|bit| costs[bit].saturating_sub(costs[0]))
			.sum::<u64>();
		verify_eq!(*cost, costs[0].checked_add(extra).or_fail()?)?;
	}
	let fresh_angle = Captures {
		exact: Arc::new(BTreeMap::from([(0, Angle::pi(1, 4)?)])),
		..bank.clone()
	};
	verify_gt!(measure(&verify(fresh_angle)?)?, costs[2])?;
	let cloned_handles = Captures {
		quantum: Arc::new((*bank.quantum).clone()),
		..bank.clone()
	};
	let same_entries = measure(&verify(cloned_handles)?)?;
	verify_gt!(same_entries, costs[0])?;
	verify_lt!(same_entries, costs[4])?;
	let separate = Captures {
		quantum: quantum(crate::BoundGate::X.matrix(policy)?)?,
		..bank
	};
	verify_gt!(measure(&verify(separate)?)?, costs[4])
}

#[gtest]
fn inconclusive_pruning_keeps_the_bound_snapshot_dispatch_and_history() -> Result<()> {
	use crate::{
		OptimizerSnapshot::Structured, PortableProvenance, PortableScopedClaim,
		classical::OptimizationLimits as Classical,
	};
	use quest_language::{
		classical::ScalarValue,
		qasm::{ExportLimits, export_syntax},
		semantic::CompileLimits,
		vm::{
			ClassicalValue, RunInputs,
			direct::{self, prepared::prepare_dispatch},
		},
	};
	let source = checked(BRANCH)?;
	let mut values = RunInputs::default();
	values.insert("b", ClassicalValue::Scalar(ScalarValue::boolean(false)))?;
	let (bound, record) = source.specialize(&values, true, CompileLimits::default())?;
	let history = [record];
	let path = PortableProvenance::unchanged(Structured(bound.verified().snapshot()));
	let entry = bound.verified().runnable().or_fail()?;
	let dispatch = prepare_dispatch(entry, quest_language::vm::InterpreterLimits::default())?;
	let objective = PortableObjective::ExactReduction;
	let ledger = BudgetLedger::new(OptimizationLimits::default());
	let original = bound.publication(&path)?.records(&[], &[], &[], &history)?;
	let winner = original.admit(&ledger, 0)?;
	let before = original.score(objective, &ledger)?;
	let active = ledger.usage();
	let limits = Classical::default();
	{
		let trial = original.reserve_edit(&ledger, limits.storage_bytes)?;
		let (work, _allowance) = ledger.pass_work(1)?;
		verify_true!(
			bound
				.optimize_classical(Classical { work, ..limits })
				.is_err()
		)?;
		drop(trial);
		verify_eq!(ledger.usage().retained_bytes, active.retained_bytes)?;
		verify_gt!(ledger.usage().work, active.work)?;
	}
	let trial = original.reserve_edit(&ledger, limits.storage_bytes)?;
	let (work, allowance) = ledger.pass_work(limits.work)?;
	let (candidate, report) = bound.optimize_classical(Classical { work, ..limits })?;
	allowance.commit(u64::try_from(report.work)?)?;
	verify_eq!(report.branches_simplified, 1)?;
	verify_ne!(candidate.verified().snapshot(), bound.verified().snapshot())?;
	let mut new_path = path.clone();
	new_path.advance(PortableScopedClaim::from_scoped(*report.claim())?, None)?;
	let proposal = candidate
		.publication(&new_path)?
		.records(&[], &[], &[], &history)?;
	let short = original.reserve_edit(&ledger, limits.storage_bytes)?;
	let before_rejection = ledger.usage();
	verify_true!(matches!(
		proposal.publish(&ledger, short, size_of_val(&report), 1),
		Err(crate::Error::StorageLimit)
	))?;
	verify_lt!(
		ledger.usage().retained_bytes,
		before_rejection.retained_bytes
	)?;
	verify_gt!(ledger.usage().work, before_rejection.work)?;
	let published = proposal.publish(
		&ledger,
		trial,
		size_of_val(&report),
		limits.compile.storage_bytes,
	)?;
	verify_gt!(ledger.usage().retained_bytes, active.retained_bytes)?;
	{
		let edit = proposal.reserve_edit(&ledger, limits.storage_bytes)?;
		let (work, allowance) = ledger.pass_work(limits.work)?;
		let (same, report) = candidate.optimize_classical(Classical { work, ..limits })?;
		allowance.commit(u64::try_from(report.work)?)?;
		verify_eq!(same.verified().snapshot(), candidate.verified().snapshot())?;
		drop(edit);
	}
	let after = proposal.score(objective, &ledger)?;
	verify_eq!(
		after,
		PortableScore::ExactReduction {
			operations: Exact(3),
			dependency_depth: Exact(3)
		}
	)?;
	verify_true!(improvement(before, published, || proposal.score(objective, &ledger))?.is_none())?;
	verify_eq!(ledger.usage().retained_bytes, active.retained_bytes)?;
	verify_gt!(ledger.usage().work, active.work)?;
	verify_eq!(path.claim().output(), Structured(history[0].output))?;
	verify_eq!(source.verified().snapshot(), history[0].input)?;
	verify_eq!(
		export_syntax(bound.syntax(), ExportLimits::default())?,
		export_syntax(source.syntax(), ExportLimits::default())?
	)?;
	let mut trace = crate::classical::fixtures::Recorder::default();
	direct::run_prepared(
		entry,
		&dispatch,
		&mut trace,
		&RunInputs::default(),
		quest_language::vm::InterpreterLimits::default(),
	)?;
	verify_eq!(trace.0, [0, 1, 1])?;
	drop(winner);
	verify_eq!(ledger.usage().retained_bytes, 0)
}

#[gtest]
fn scoring_shortfalls_leave_the_previous_publication_live() -> Result<()> {
	use crate::{OptimizerSnapshot::Structured, PortableProvenance};
	let input = checked(BRANCH)?;
	let path = PortableProvenance::unchanged(Structured(input.verified().snapshot()));
	let program = input.publication(&path)?;
	let objective = PortableObjective::ExactReduction;
	let evaluate = |ledger: &BudgetLedger| program.score(objective, ledger);
	let baseline = BudgetLedger::new(OptimizationLimits::default());
	let before = evaluate(&baseline)?;
	let used = baseline.usage();
	let exact = BudgetLedger::new(OptimizationLimits::new(used.work, used.peak_bytes)?);
	verify_eq!(evaluate(&exact)?, before)?;
	verify_eq!(exact.usage(), used)?;
	for work in [false, true] {
		let ledger = if work {
			BudgetLedger::new(OptimizationLimits::new(
				used.work.checked_sub(1).or_fail()?,
				used.peak_bytes,
			)?)
		} else {
			BudgetLedger::new(OptimizationLimits::new(
				used.work,
				used.peak_bytes.checked_sub(1).or_fail()?,
			)?)
		};
		let error = evaluate(&ledger).unwrap_err();
		verify_true!(matches!(
			(work, error),
			(true, crate::Error::WorkLimit) | (false, crate::Error::StorageLimit)
		))?;
		verify_eq!(ledger.usage().retained_bytes, 0)?;
	}
	let first = program.admit(&baseline, 0)?;
	let second = program.admit(&baseline, 0)?;
	let work = baseline.usage().work.checked_sub(1).or_fail()?;
	drop((first, second));
	let ledger = BudgetLedger::new(OptimizationLimits::new(
		work,
		OptimizationLimits::default().max_bytes(),
	)?);
	let original = program.admit(&ledger, 0)?;
	let active = ledger.usage();
	let proposal = program.admit(&ledger, 0)?;
	verify_true!(matches!(
		improvement(before, proposal, || evaluate(&ledger)),
		Err(crate::Error::WorkLimit)
	))?;
	verify_eq!(ledger.usage().retained_bytes, active.retained_bytes)?;
	verify_gt!(ledger.usage().work, active.work)?;
	drop(original);
	verify_eq!(ledger.usage().retained_bytes, 0)
}

pub(super) fn publish_reduction(input: &Invocation) -> Result<()> {
	use crate::{
		OptimizerSnapshot::Structured, PortableProvenance, PortableScopedClaim,
		StructuredQuantumOptions,
	};
	let ledger = BudgetLedger::new(OptimizationLimits::default());
	let objective = PortableObjective::CliffordTStructural;
	let path = PortableProvenance::unchanged(Structured(input.verified().snapshot()));
	let incumbent = input.publication(&path)?;
	let first = incumbent.admit(&ledger, 0)?;
	let before = incumbent.score(objective, &ledger)?;
	let options = StructuredQuantumOptions::default();
	let trial = incumbent.reserve_edit(&ledger, options.storage_bytes)?;
	let (work, allowance) = ledger.pass_work(options.work)?;
	let (optimized, report) =
		input.optimize_quantum(StructuredQuantumOptions { work, ..options })?;
	allowance.commit(u64::try_from(report.work)?)?;
	verify_eq!(report.inverse_pairs, 1)?;
	let mut next = path.clone();
	next.advance(PortableScopedClaim::from_scoped(*report.claim())?, None)?;
	drop(report);
	let publication = optimized.publication(&next)?;
	let proposal = publication.publish(&ledger, trial, 0, options.compile.storage_bytes)?;
	let both = ledger.usage();
	let (after, selected) =
		improvement(before, proposal, || publication.score(objective, &ledger))?.or_fail()?;
	verify_eq!(
		after,
		PortableScore::CliffordT {
			t_count: Exact(4),
			t_depth: Exact(4),
			multi_qubit_count: Exact(0),
			dependency_depth: Exact(7),
			total_operations: Exact(8)
		}
	)?;
	verify_eq!(ledger.usage().retained_bytes, both.retained_bytes)?;
	drop(first);
	let accepted = ledger.usage();
	verify_lt!(accepted.retained_bytes, both.retained_bytes)?;
	verify_gt!(accepted.retained_bytes, 0)?;
	let tie = publication.admit(&ledger, 0)?;
	verify_true!(improvement(after, tie, || publication.score(objective, &ledger))?.is_none())?;
	verify_eq!(ledger.usage().retained_bytes, accepted.retained_bytes)?;
	verify_eq!(
		next.claim().output(),
		Structured(optimized.verified().snapshot())
	)?;
	drop(selected);
	verify_eq!(ledger.usage().retained_bytes, 0)
}
