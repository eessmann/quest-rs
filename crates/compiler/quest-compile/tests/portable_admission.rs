use googletest::{Result, prelude::*};
use quest_compile::{
	BeamOptions, BudgetUsage, Constructed, OptimizationLimits, PortableObjective,
	PortableOptimizer, PortableOptions, Program, StopReason,
};

const OBJECTIVES: [PortableObjective; 2] = [
	PortableObjective::ExactReduction,
	PortableObjective::CliffordTStructural,
];

const fn shortfalls(used: BudgetUsage) -> [(u64, u64, StopReason); 2] {
	[
		(
			used.work.saturating_sub(1),
			used.peak_bytes,
			StopReason::WorkLimit,
		),
		(
			used.work,
			used.peak_bytes.saturating_sub(1),
			StopReason::StorageLimit,
		),
	]
}

#[gtest]
fn discarded_loop_rewrites_charge_the_body_and_release_both_checks() -> Result<()> {
	for objective in OBJECTIVES {
		let mut previous = 0;
		for pairs in [1, 500] {
			let body = "h q; h q; ".repeat(pairs);
			let source = format!("qubit q; for int i in [0:99] {{ {body} }}");
			let program = Program::<Constructed>::parse(&source, "loop.qasm")?.verify()?;
			let snapshot = program.ssa().snapshot();
			let search = |limits| {
				let options = PortableOptions::default()
					.with_objective(objective)
					.with_limits(limits);
				PortableOptimizer::from_verified(program.clone(), options)
			};
			let optimizer = search(OptimizationLimits::default())?;
			let input = optimizer.ledger().usage();
			let outcome = optimizer.search(BeamOptions::default())?;
			expect_eq!(outcome.stop_reason(), StopReason::Complete);
			expect_eq!(outcome.report().generated(), 2);
			expect_eq!(outcome.report().admitted(), 0);
			expect_eq!(outcome.value().ssa().snapshot(), snapshot);
			let used = outcome.budget();
			expect_gt!(used.work.saturating_sub(input.work), previous);
			previous = used.work.saturating_sub(input.work);
			expect_gt!(used.peak_bytes, input.retained_bytes.saturating_mul(2));
			expect_eq!(used.retained_bytes, input.retained_bytes);
			let ledger = outcome.ledger().clone();
			expect_eq!(used, ledger.usage());
			drop(outcome);
			expect_eq!(ledger.usage().retained_bytes, 0);
			expect_eq!(ledger.usage().work, used.work);
			let exact = search(OptimizationLimits::new(used.work, used.peak_bytes)?)?
				.search(BeamOptions::default())?;
			expect_eq!(exact.budget(), used);
			expect_eq!(exact.stop_reason(), StopReason::Complete);
			for (work, bytes, reason) in shortfalls(used) {
				let short =
					search(OptimizationLimits::new(work, bytes)?)?.search(BeamOptions::default())?;
				expect_eq!(short.stop_reason(), reason);
				expect_eq!(short.value().ssa().snapshot(), snapshot);
				expect_eq!(short.report().admitted(), 0);
				expect_eq!(short.budget().retained_bytes, input.retained_bytes);
			}
		}
	}
	Ok(())
}

#[gtest]
fn finite_reduction_admits_generation_and_scoring_before_replacing_the_input() -> Result<()> {
	use quest_compile::{Gate, QuantumRegionBuilder};
	let beam = BeamOptions::new(1, 1, 1, 1)?;
	for objective in OBJECTIVES {
		for reduce in [false, true] {
			let mut builder = QuantumRegionBuilder::new(1, 0)?;
			let wire = builder.qubit(0)?;
			if reduce {
				builder.gate(Gate::H, &[wire], &[])?;
				builder.gate(Gate::H, &[wire], &[])?;
			}
			builder.gate(Gate::T, &[wire], &[])?;
			let region = builder.finish()?;
			let search = |limits| {
				let options = PortableOptions::default()
					.with_objective(objective)
					.with_limits(limits);
				PortableOptimizer::from_region(region.clone(), options)
			};
			let optimizer = search(OptimizationLimits::default())?;
			let input = optimizer.ledger().usage();
			let outcome = optimizer.search(beam)?;
			let used = outcome.budget();
			expect_eq!(outcome.report().admitted(), usize::from(reduce));
			expect_eq!(outcome.value().occurrences().len(), 1);
			expect_gt!(used.peak_bytes, input.retained_bytes.saturating_mul(2));
			expect_eq!(outcome.ledger().usage(), used);
			let exact =
				search(OptimizationLimits::new(used.work, used.peak_bytes)?)?.search(beam)?;
			expect_eq!(exact.budget(), used);
			expect_eq!(exact.report().admitted(), usize::from(reduce));
			for (work, bytes, reason) in shortfalls(used) {
				let short = search(OptimizationLimits::new(work, bytes)?)?.search(beam)?;
				expect_eq!(short.stop_reason(), reason);
				expect_eq!(short.value().snapshot_id(), region.snapshot_id());
				expect_eq!(short.report().admitted(), 0);
				expect_eq!(short.report().before_score(), short.report().after_score());
				expect_eq!(short.budget().retained_bytes, input.retained_bytes);
			}
		}
	}
	Ok(())
}

#[gtest]
fn bound_search_holds_the_ideal_and_both_publications_through_validation() -> Result<()> {
	use quest_compile::{Angle, Gate, QuantumRegionBuilder};
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	let wire = builder.qubit(0)?;
	let theta = builder.parameter("theta")?;
	builder.gate(Gate::H, &[wire], &[])?;
	builder.gate(Gate::H, &[wire], &[])?;
	builder.gate(Gate::Rz(Angle::parameter(theta)?), &[wire], &[])?;
	let region = builder.finish()?;
	let bound = region.clone().bind(&[(theta, 0.25)])?;
	let beam = BeamOptions::new(1, 1, 1, 1)?;
	for objective in OBJECTIVES {
		let search = |limits| {
			let options = PortableOptions::default()
				.with_objective(objective)
				.with_limits(limits);
			PortableOptimizer::from_bound(bound.clone(), options)
		};
		let optimizer = search(OptimizationLimits::default())?;
		let input = optimizer.ledger().usage();
		let outcome = optimizer.search(beam)?;
		let used = outcome.budget();
		expect_eq!(outcome.report().admitted(), 1);
		expect_eq!(outcome.value().instructions().len(), 1);
		expect_eq!(
			outcome.report().source_binding().or_fail()?.1.get(&theta),
			Some(&0.25)
		);
		let ledger = outcome.ledger().clone();
		expect_eq!(ledger.usage(), used);
		expect_gt!(
			used.peak_bytes,
			input
				.retained_bytes
				.saturating_add(used.retained_bytes)
				.saturating_add(u64::try_from(region.retained_bytes()?)?)
		);
		drop(outcome);
		expect_eq!(ledger.usage().retained_bytes, 0);
		let exact = search(OptimizationLimits::new(used.work, used.peak_bytes)?)?.search(beam)?;
		expect_eq!(exact.budget(), used);
		expect_eq!(exact.report().admitted(), 1);
		for (work, bytes, reason) in shortfalls(used) {
			let short = search(OptimizationLimits::new(work, bytes)?)?.search(beam)?;
			expect_eq!(short.stop_reason(), reason);
			expect_eq!(short.value().snapshot_id(), bound.snapshot_id());
			expect_eq!(short.report().admitted(), 0);
			expect_true!(short.report().source_binding().is_none());
			expect_eq!(short.budget().retained_bytes, input.retained_bytes);
			expect_eq!(short.budget(), short.ledger().usage());
		}
	}
	Ok(())
}

#[gtest]
fn staged_search_admits_the_required_copy_before_spending_clone_work() -> Result<()> {
	use quest_compile::{
		BudgetLedger, CompilerError, Error, Gate, PortableBeamPass, QuantumRegionBuilder, Staged,
	};
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	let q = builder.qubit(0)?;
	builder.gate(Gate::H, &[q], &[])?;
	builder.gate(Gate::H, &[q], &[])?;
	let region = builder.finish()?;
	let options = PortableOptions::default();
	let beam = BeamOptions::new(1, 1, 1, 1)?;
	let optimizer = PortableOptimizer::from_region(region.clone(), options.clone())?;
	let input = optimizer.ledger().usage();
	let direct = optimizer.search(beam)?;
	let work = OptimizationLimits::default().max_work();
	let staged = Staged::new(region.clone());
	let pass = PortableBeamPass(options, beam);
	let short = BudgetLedger::new(OptimizationLimits::new(
		work,
		input.retained_bytes.saturating_mul(2).saturating_sub(1),
	)?);
	let failure = staged.apply(pass.clone(), &short).err().or_fail()?;
	expect_true!(matches!(
		failure.cause,
		CompilerError::Semantic(Error::StorageLimit)
	));
	expect_eq!(
		failure.completed.value().snapshot_id(),
		region.snapshot_id()
	);
	expect_eq!(short.usage().work, input.work);
	expect_eq!(short.usage().retained_bytes, 0);

	// Only the rollback snapshot is extra. The copy is the search input.
	let peak = direct
		.budget()
		.peak_bytes
		.saturating_add(input.retained_bytes);
	let exact = BudgetLedger::new(OptimizationLimits::new(work, peak)?);
	let (_, report) = failure.completed.clone().apply(pass.clone(), &exact)?;
	expect_eq!(report.admitted(), 1);
	expect_eq!(report.stop_reason(), StopReason::CandidateLimit);
	expect_eq!(exact.usage().peak_bytes, peak);
	for (work, bytes, reason) in shortfalls(exact.usage()) {
		let ledger = BudgetLedger::new(OptimizationLimits::new(work, bytes)?);
		let (result, report) = failure.completed.clone().apply(pass.clone(), &ledger)?;
		expect_eq!(report.stop_reason(), reason);
		expect_eq!(report.admitted(), 0);
		expect_eq!(result.value().snapshot_id(), region.snapshot_id());
		expect_eq!(ledger.usage().retained_bytes, 0);
	}
	Ok(())
}

#[gtest]
fn staged_search_accounts_for_the_snapshot_returned_on_failure() -> Result<()> {
	use quest_compile::{BudgetLedger, Gate, PortableBeamPass, QuantumRegionBuilder, Staged};
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	let q = builder.qubit(0)?;
	builder.gate(Gate::H, &[q], &[])?;
	builder.gate(Gate::H, &[q], &[])?;
	let region = builder.finish()?;
	let options = PortableOptions::default();
	let beam = BeamOptions::new(1, 1, 1, 1)?;
	let direct = PortableOptimizer::from_region(region.clone(), options.clone())?.search(beam)?;
	expect_eq!(direct.report().admitted(), 1);
	// A staged search also owns a rollback snapshot until the claim composes.
	let usage = direct.budget();
	let ledger = BudgetLedger::new(OptimizationLimits::new(
		OptimizationLimits::default().max_work(),
		usage.peak_bytes,
	)?);
	let (result, report) =
		Staged::new(region.clone()).apply(PortableBeamPass(options, beam), &ledger)?;
	expect_eq!(report.admitted(), 0);
	expect_eq!(result.value().snapshot_id(), region.snapshot_id());
	expect_eq!(ledger.usage().retained_bytes, 0);
	Ok(())
}

#[gtest]
fn structured_search_composes_only_steps_since_entry() -> Result<()> {
	use quest_compile::{
		BudgetLedger, PortableBeamPass, PortableClaimKind, Staged, StructuredQuantumPass,
	};
	let program =
		Program::<Constructed>::parse("qubit q; h q; h q; t q;", "claims.qasm")?.verify()?;
	let ledger = BudgetLedger::new(OptimizationLimits::default());
	let (reduced, _) =
		Staged::from_verified(program).apply(StructuredQuantumPass::default(), &ledger)?;
	let earlier = *reduced.claim();
	verify_ne!(earlier.input(), earlier.output())?;
	let pass = PortableBeamPass(PortableOptions::default(), BeamOptions::default());
	let (result, report) = reduced.clone().apply(pass.clone(), &ledger)?;
	expect_eq!(report.stop_reason(), StopReason::Complete);
	expect_eq!(report.claim().kind(), PortableClaimKind::Unchanged);
	expect_eq!(report.claim().input(), earlier.output());
	expect_eq!(report.claim().output(), earlier.output());
	expect_true!(report.selected_steps().is_empty());
	expect_eq!(*result.claim(), earlier);
	expect_eq!(result.provenance().selected_steps(), &[earlier]);
	expect_eq!(result.value().provenance().selected_steps(), &[earlier]);

	let small = BudgetLedger::new(OptimizationLimits::new(
		OptimizationLimits::default().max_work(),
		1024 * 1024,
	)?);
	let (incumbent, report) = reduced.apply(pass, &small)?;
	expect_eq!(report.stop_reason(), StopReason::StorageLimit);
	expect_eq!(report.claim().kind(), PortableClaimKind::Unchanged);
	expect_eq!(report.claim().input(), earlier.output());
	expect_eq!(incumbent.provenance().selected_steps(), &[earlier]);
	Ok(())
}

#[cfg(feature = "synthesis")]
#[gtest]
fn improving_search_preserves_the_prior_certificate_and_counts_its_error_once() -> Result<()> {
	use quest_compile::{
		BudgetLedger, NativeSynthesis, PortableBeamPass, PortableClaimKind, Staged,
		StructuredRotationSynthesisPass,
	};
	let program =
		Program::<Constructed>::parse("qubit q; rz(0.0) q; h q; h q; t q;", "certified.qasm")?
			.verify()?;
	let ledger = BudgetLedger::new(OptimizationLimits::default());
	let (certified, synthesis) = Staged::from_verified(program).apply(
		StructuredRotationSynthesisPass {
			client: &NativeSynthesis::default(),
			epsilon_per_rotation: 0.1,
			seed: 17,
			limits: quest_math::Limits::default(),
		},
		&ledger,
	)?;
	let prior = *certified.claim();
	verify_eq!(prior.kind(), PortableClaimKind::GlobalCertified)?;
	let bound = synthesis.operator_error_bound().or_fail()?;
	let (result, report) = certified.apply(
		PortableBeamPass(PortableOptions::default(), BeamOptions::default()),
		&ledger,
	)?;
	verify_eq!(report.admitted(), 1)?;
	expect_eq!(report.claim().input(), prior.output());
	expect_eq!(report.selected_steps(), &[*report.claim()]);
	expect_eq!(*result.claim(), prior.compose(*report.claim())?);
	for path in [result.provenance(), result.value().provenance()] {
		expect_eq!(path.selected_steps(), &[prior, *report.claim()]);
		expect_eq!(path.operator_error_bound(), Some(bound));
	}
	Ok(())
}

#[gtest]
fn portable_pass_holds_the_selected_snapshot_until_handoff() -> Result<()> {
	use quest_compile::{BudgetLedger, PortableBeamPass, PortablePassExt};
	let verified =
		Program::<Constructed>::parse("qubit q; h q; h q; t q;", "pass.qasm")?.verify()?;
	let ledger = BudgetLedger::new(OptimizationLimits::default());
	let result = verified.run_pass(
		PortableBeamPass(PortableOptions::default(), BeamOptions::default()),
		&ledger,
	)?;
	expect_eq!(result.report().admitted(), 1);
	expect_ge!(
		ledger.usage().retained_bytes,
		u64::try_from(result.value().retained_bytes()?)?
	);
	let _ = result.into_parts();
	expect_eq!(ledger.usage().retained_bytes, 0);
	Ok(())
}

#[gtest]
fn cloned_reports_keep_the_selected_steps_charged_after_the_program_drops() -> Result<()> {
	use quest_compile::{Gate, QuantumRegionBuilder};
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	let q = builder.qubit(0)?;
	builder.gate(Gate::H, &[q], &[])?;
	builder.gate(Gate::H, &[q], &[])?;
	let region = builder.finish()?;
	let bound = region.clone().bind(&[])?;
	let verified = Program::from_bound_region(bound.clone())?.verify()?;
	let options = PortableOptions::default();
	let beam = BeamOptions::new(1, 1, 1, 1)?;
	check_report_clone(PortableOptimizer::from_region(region, options.clone())?.search(beam)?)?;
	check_report_clone(PortableOptimizer::from_bound(bound, options.clone())?.search(beam)?)?;
	check_report_clone(PortableOptimizer::from_verified(verified, options)?.search(beam)?)
}

fn check_report_clone<T: quest_compile::PortableStage>(
	outcome: quest_compile::PortableOutcome<T>,
) -> Result<()> {
	let ledger = outcome.ledger().clone();
	let used = outcome.budget();
	let report = outcome.report().clone();
	verify_eq!(report.selected_steps().len(), 1)?;
	expect_eq!(
		report.selected_steps(),
		outcome.provenance().selected_steps()
	);
	expect_eq!(ledger.usage(), used);
	drop(outcome);
	expect_ge!(
		ledger.usage().retained_bytes,
		u64::try_from(size_of_val(report.selected_steps()))?
	);
	expect_lt!(ledger.usage().retained_bytes, used.retained_bytes);
	drop(report);
	expect_eq!(ledger.usage().retained_bytes, 0);
	expect_eq!(ledger.usage().work, used.work);
	Ok(())
}

#[gtest]
fn admission_counts_the_staged_provenance_separately_from_the_report_and_verified_program()
-> Result<()> {
	use quest_compile::{ArtifactLimits, Executable};
	let verified =
		Program::<Constructed>::parse("qubit q; h q; h q; t q;", "claims.qasm")?.verify()?;
	let optimizer = PortableOptimizer::from_verified(verified, PortableOptions::default())?;
	let outcome = optimizer.search(BeamOptions::default())?;
	let ledger = outcome.ledger().clone();
	let used = outcome.budget();
	let report = outcome.report().clone();
	let bytes = u64::try_from(size_of_val(report.selected_steps()))?;
	verify_gt!(bytes, 0)?;
	let program = outcome.into_value();
	expect_ge!(
		used.retained_bytes
			.saturating_sub(ledger.usage().retained_bytes),
		u64::try_from(program.retained_bytes()?)?.saturating_add(bytes)
	);
	drop(report);
	expect_eq!(ledger.usage().retained_bytes, 0);

	let limits = ArtifactLimits::default();
	let encoded = program.compile()?.export_compiled(limits)?;
	let loaded = Program::<Executable>::load_compiled(&encoded, limits)?.into_verified();
	let history = u64::try_from(size_of_val(loaded.provenance().historical_claims()))?;
	verify_gt!(history, 0)?;
	let retained = u64::try_from(loaded.retained_bytes()?)?;
	let optimizer = PortableOptimizer::from_verified(loaded, PortableOptions::default())?;
	let admitted = optimizer.ledger().usage();
	expect_ge!(admitted.retained_bytes, retained.saturating_add(history));
	let loaded = Program::<Executable>::load_compiled(&encoded, limits)?.into_verified();
	let short = OptimizationLimits::new(admitted.work, admitted.retained_bytes.saturating_sub(1))?;
	expect_true!(matches!(
		PortableOptimizer::from_verified(loaded, PortableOptions::default().with_limits(short)),
		Err(quest_compile::Error::StorageLimit)
	));
	Ok(())
}
