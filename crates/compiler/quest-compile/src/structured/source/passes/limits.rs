use super::*;

#[gtest]
fn an_unchanged_entry_still_honors_compilation_limits() -> Result<()> {
	use quest_language::diagnostic::ResourceKind;
	let original = compile("qubit q; x q;")?;
	let defaults = OptimizationLimits::default();
	let (_, report) = original.optimize_classical(defaults)?;
	let exact = OptimizationLimits {
		work: report.work,
		rounds: report.analysis_rounds,
		compile: CompileLimits {
			blocks: 1,
			..defaults.compile
		},
		..defaults
	};
	let (owner, second) = original.optimize_classical(exact)?;
	verify_eq!(owner.verified().snapshot(), original.verified().snapshot())?;
	verify_eq!(second, report)?;
	for (limits, resource) in [
		(
			OptimizationLimits {
				compile: CompileLimits {
					blocks: 0,
					..exact.compile
				},
				..exact
			},
			ResourceKind::CompileBlocks,
		),
		(
			OptimizationLimits {
				work: exact.work.checked_sub(1).or_fail()?,
				..exact
			},
			ResourceKind::OptimizationWork,
		),
		(
			OptimizationLimits {
				rounds: exact.rounds.checked_sub(1).or_fail()?,
				..exact
			},
			ResourceKind::OptimizationRounds,
		),
		(
			OptimizationLimits {
				storage_bytes: 1,
				..exact
			},
			ResourceKind::StorageBytes,
		),
	] {
		let error = original.optimize_classical(limits).unwrap_err();
		let usage = error.resource.or_fail()?;
		verify_eq!(usage.resource, resource)?;
		if resource == ResourceKind::OptimizationRounds {
			verify_eq!(usage.limit, u64::try_from(limits.rounds)?)?;
		}
	}
	Ok(())
}

#[gtest]
fn source_and_rollback_stay_live_through_the_second_analysis() -> Result<()> {
	use quest_language::diagnostic::ResourceKind;
	let text = "input int n; qubit q; if(n==1){x q;}else{reset q;} output int out=n+1;";
	let original = compile(&(" ".repeat(128 * 1024) + text))?;
	let mut inputs = RunInputs::default();
	inputs.insert("n", integer(1)?)?;
	let short = CompileLimits {
		storage_bytes: 64 * 1024,
		..Default::default()
	};
	verify_true!(original.specialize(&inputs, true, short).is_err())?;
	let (bound, record) = original.specialize(&inputs, true, CompileLimits::default())?;
	let run = InterpreterLimits::default();
	let entry = bound.verified().runnable().or_fail()?;
	let dispatch = prepare_dispatch(entry, run)?;
	let (_, report) = bound.optimize_classical(OptimizationLimits::default())?;
	verify_eq!(report.branches_simplified, 1)?;
	let exact = OptimizationLimits {
		rounds: report.analysis_rounds,
		work: report.work,
		..Default::default()
	};
	let (mut low, mut high) = (short.storage_bytes, exact.storage_bytes);
	while high.saturating_sub(low) > 1 {
		let mid = usize::midpoint(low, high);
		if bound
			.optimize_classical(OptimizationLimits {
				storage_bytes: mid,
				..exact
			})
			.is_ok()
		{
			high = mid;
		} else {
			low = mid;
		}
	}
	let (accepted, _) = bound.optimize_classical(OptimizationLimits {
		storage_bytes: high,
		..exact
	})?;
	verify_ne!(accepted.verified().snapshot(), record.output)?;
	for (limits, resource) in [
		(
			OptimizationLimits {
				storage_bytes: low,
				..exact
			},
			ResourceKind::StorageBytes,
		),
		(
			OptimizationLimits {
				work: exact.work.checked_sub(1).or_fail()?,
				..exact
			},
			ResourceKind::OptimizationWork,
		),
		(
			OptimizationLimits {
				rounds: exact.rounds.checked_sub(1).or_fail()?,
				..exact
			},
			ResourceKind::OptimizationRounds,
		),
	] {
		let error = bound.optimize_classical(limits).err().or_fail()?;
		let usage = error.resource.or_fail()?;
		verify_eq!(usage.resource, resource)?;
		if resource == ResourceKind::OptimizationRounds {
			verify_eq!(usage.limit, u64::try_from(limits.rounds)?)?;
		}
	}
	let mut trace = Recorder::default();
	let result = direct::run_prepared(entry, &dispatch, &mut trace, &RunInputs::default(), run)?;
	verify_eq!(trace.0, [0])?;
	verify_eq!(result.outputs.get("out"), Some(&integer(2)?))?;
	verify_eq!(bound.verified().snapshot(), record.output)?;
	verify_eq!(bound.original().verified().snapshot(), record.input)
}
