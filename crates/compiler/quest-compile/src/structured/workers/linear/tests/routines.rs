use super::{Proposal, *};
use crate::{
	BudgetLedger, OptimizationLimits, PortableProvenance, StructuredRotationSynthesisPass,
	structured::source::{Invocation, Template},
};
use quest_language::{
	SourceId, SourceMap, SourceSnapshot, ssa::Captures, syntax, vm::InterpreterLimits,
};

fn linked(text: &str) -> Result<Invocation> {
	let source = SourceSnapshot::new(SourceId::new(1), "worker.qasm", text);
	let tokens = syntax::lex(&source, syntax::ParseLimits::default())?;
	let template = Template::load(&tokens, SourceMap::try_from(vec![source])?, vec![])?;
	Ok(template.bind(&Captures::default(), &[])?)
}

fn path(source: &Invocation) -> PortableProvenance {
	PortableProvenance::unchanged(OptimizerSnapshot::Structured(source.verified().snapshot()))
}

fn request<G: RotationGenerator>(client: &G) -> StructuredRotationSynthesisPass<'_, G> {
	StructuredRotationSynthesisPass {
		client,
		epsilon_per_rotation: 0.125,
		seed: 19,
		limits: Limits::default(),
	}
}

#[gtest]
fn shared_gate_issues_one_certificate_and_counts_every_use() -> Result<()> {
	let source = linked(SHARED)?;
	let original = path(&source);
	let ledger = BudgetLedger::new(OptimizationLimits::default());
	let result = source
		.publication(&original)?
		.synthesize_rotations(request(&Proposal(vec![])), &ledger)?;
	let output = OptimizerSnapshot::Structured(result.invocation.verified().snapshot());
	verify_ne!(original.claim().output(), output)?;
	verify_eq!(result.report.claim().input(), original.claim().output())?;
	verify_eq!(result.report.claim().output(), output)?;
	verify_eq!(result.report.rotations.len(), 1)?;
	verify_eq!(
		result.report.operator_error_bound(),
		Some(&std::ops::Div::div(
			crate::RBig::from(3u32),
			crate::RBig::from(8u32)
		))
	)?;
	verify_eq!(result.provenance.selected_steps().len(), 1)?;
	verify_eq!(result.evidence.len(), 1)?;
	let mut replay = Replay::default();
	quest_language::vm::direct::run(
		result.invocation.verified().runnable().or_fail()?,
		&mut replay,
		&RunInputs::default(),
		InterpreterLimits::default(),
	)?;
	verify_true!(replay.0.is_empty())?;
	verify_gt!(result.allowance.bytes(), 0)?;
	verify_ge!(ledger.usage().retained_bytes, result.allowance.bytes())?;
	drop(result);
	verify_eq!(ledger.usage().retained_bytes, 0)
}

pub(super) fn check_bound(text: &str, expected: Option<&crate::RBig>) -> Result<()> {
	let source = linked(text)?;
	let ledger = BudgetLedger::new(OptimizationLimits::default());
	let result = source
		.publication(&path(&source))?
		.synthesize_rotations(request(&Proposal(vec![])), &ledger)?;
	verify_false!(result.report.rotations.is_empty())?;
	verify_eq!(result.report.operator_error_bound(), expected)
		.with_failure_message(|| text.to_owned())?;
	verify_eq!(
		result.report.claim().kind(),
		if expected.is_some() {
			PassClaim::GlobalCertified
		} else {
			PassClaim::LocalCertified
		}
	)?;
	verify_eq!(result.provenance.cumulative_error(), expected)?;
	for (i, certificate) in result.report.rotations.iter().enumerate() {
		verify_eq!(certificate.seed, 19_u64.saturating_add(u64::try_from(i)?))?;
		verify_true!(certificate.outputs.is_empty())?;
	}
	Ok(())
}

const SHARED: &str =
	"gate turn q { rz(0.15) q; } gate twice a { turn a; turn a; } qubit q; twice q; turn q;";

#[gtest]
fn a_failed_worker_publication_preserves_the_last_admitted_edit_and_its_lease() -> Result<()> {
	let source = linked(SHARED)?;
	let original = path(&source);
	let input = source.publication(&original)?;
	let run =
		|ledger: &BudgetLedger| input.synthesize_rotations(request(&Proposal(vec![])), ledger);
	let ledger = BudgetLedger::new(OptimizationLimits::default());
	let result = run(&ledger)?;
	let cost = ledger.usage();
	verify_true!(result.invocation.publication(&original).is_err())?;
	let current = result.invocation.publication(&result.provenance)?.records(
		&[],
		&[],
		&result.evidence,
		&[],
	)?;
	let proposal = Proposal(vec![]);
	let mut bad = request(&proposal);
	bad.epsilon_per_rotation = f64::NAN;
	verify_true!(current.synthesize_rotations(bad, &ledger).is_err())?;
	verify_eq!(ledger.usage().retained_bytes, cost.retained_bytes)?;
	let unchanged = current.synthesize_rotations(request(&Proposal(vec![])), &ledger)?;
	verify_eq!(unchanged.report.claim().kind(), PassClaim::Unchanged)?;
	verify_eq!(unchanged.provenance.selected_steps().len(), 1)?;
	verify_eq!(
		unchanged.provenance.cumulative_error(),
		result.report.operator_error_bound()
	)?;
	verify_eq!(
		unchanged.invocation.verified().snapshot(),
		result.invocation.verified().snapshot()
	)?;
	drop((result, unchanged));
	verify_eq!(ledger.usage().retained_bytes, 0)?;
	for (work, bytes, ok) in [
		(cost.work, cost.peak_bytes, true),
		(cost.work.checked_sub(1).or_fail()?, cost.peak_bytes, false),
		(cost.work, cost.peak_bytes.checked_sub(1).or_fail()?, false),
	] {
		let limited = BudgetLedger::new(OptimizationLimits::new(work, bytes)?);
		let attempted = run(&limited);
		verify_eq!(attempted.is_ok(), ok).with_failure_message(|| {
			format!("admission {work}, {bytes}, {:?}", attempted.as_ref().err())
		})?;
		drop(attempted);
		verify_eq!(limited.usage().retained_bytes, 0)?;
		verify_gt!(limited.usage().work, 0)?;
	}
	Ok(())
}

#[cfg(all(feature = "workers", target_os = "linux"))]
#[gtest]
fn accepted_zx_deletion_preserves_the_last_shared_binding_failure_before_any_effect() -> Result<()>
{
	use quest_language::vm::direct::{self, prepared::prepare_dispatch};
	use quest_optimizer_protocol::Outcome;
	let source = linked(
		"gate leaf(t) a { h a; h a; rz(1.0/t) a; } gate pair(t) a,b { ctrl @ leaf(t) a,b; negctrl @ leaf(t-1.0) b,a; } qubit a; qubit b; inv @ pair(1.0) a,b;",
	)?;
	let (dir, client) = super::zx::worker(Outcome::Candidate {
		sequence: Sequence {
			qubits: 1,
			operations: vec![],
		},
		engine: "fixture".into(),
		precision_bits: 0,
	})?;
	let ledger = BudgetLedger::new(OptimizationLimits::default());
	let pass = crate::StructuredZxPass {
		client: &client,
		seed: 17,
		limits: Limits::default(),
	};
	let selected = source
		.publication(&path(&source))?
		.optimize_zx(pass, &ledger)?;
	drop(dir);
	verify_eq!(selected.report.claim().kind(), PassClaim::ExactReplayed)?;
	verify_true!(selected.evidence.is_empty())?;
	let [proof] = selected.report.accepted.as_slice() else {
		return fail!("one checked deletion");
	};
	verify_true!(proof.outputs.is_empty())?;
	verify_eq!(proof.occurrences.len(), 2)?;
	let mut expected = None;
	for invocation in [&source, &selected.invocation] {
		let entry = invocation.verified().runnable().or_fail()?;
		let limits = InterpreterLimits::default();
		let prepared = prepare_dispatch(entry, limits)?;
		for replay in [false, true] {
			let mut trace = Replay::default();
			let error = if replay {
				direct::run_prepared(entry, &prepared, &mut trace, &RunInputs::default(), limits)
			} else {
				direct::run(entry, &mut trace, &RunInputs::default(), limits)
			}
			.unwrap_err();
			verify_true!(trace.0.is_empty())?;
			let location = invocation.diagnostic(&error).occurrence.or_fail()?;
			verify_eq!(invocation.sources().slice(location)?, "1.0")?;
			verify_true!(matches!(
				error.cause,
				quest_language::vm::RuntimeCause::Value(
					quest_language::classical::ValueError::DivisionByZero
				)
			))?;
			let actual = (
				location,
				error.completed_measurements,
				error.completed_resets,
			);
			if let Some(previous) = expected {
				verify_eq!(actual, previous)?;
			}
			expected = Some(actual);
		}
	}
	Ok(())
}
#[derive(Default)]
struct Turns(Vec<(u64, bool, Option<bool>)>);
impl QuantumBackend for Turns {
	type Error = std::io::Error;
	fn apply_gate(&mut self, request: GateRequest<'_>) -> std::io::Result<()> {
		let (G::Rz, [0], [theta]) = (request.gate, request.targets, request.parameters) else {
			return Err(std::io::Error::other("expected a single rotation"));
		};
		let sign = match request.controls {
			[] => None,
			[s] if s.qubit == 1 => Some(s.positive),
			_ => return Err(std::io::Error::other("unexpected operands")),
		};
		self.0.push((theta.to_bits(), request.inverse, sign));
		Ok(())
	}
	fn measure(&mut self, _: usize) -> std::io::Result<bool> {
		Err(std::io::Error::other("unexpected measurement"))
	}
	fn reset(&mut self, _: usize) -> std::io::Result<()> {
		Err(std::io::Error::other("unexpected reset"))
	}
	fn barrier(&mut self, _: &[usize]) -> std::io::Result<()> {
		Err(std::io::Error::other("unexpected barrier"))
	}
}

#[gtest]
fn certified_uses_under_select_and_conjugation_exclude_an_opaque_rotation() -> Result<()> {
	use proptest::test_runner::{Config, RngAlgorithm, TestCaseError, TestRng, TestRunner};
	use quest_language::vm::direct;
	use quest_language::{
		Routine, Unitary,
		quantum::{Gate, QuantumRegionBuilder},
		semantic::builder::{Builder, imports::GateImports},
	};
	let limits = CompileLimits::default();
	let source = linked(SHARED)?;
	let turn_id = source
		.verified()
		.program()
		.routines
		.iter()
		.find(|r| r.name == "turn")
		.or_fail()?
		.id;
	let turn = source.original().routine::<Unitary>(turn_id)?;
	let zero = turn.conjugated_by(&turn, limits)?;
	let selected = zero.select(&turn, limits)?;
	let mut b = QuantumRegionBuilder::new(1, 0)?;
	b.gate(Gate::Rz(crate::Angle::pi(1, 1)?), &[b.qubit(0)?], &[])?;
	let opaque = Routine::<Unitary>::from_region(&b.finish()?, limits)?;
	let check = |count: usize| -> Result<_> {
		let mut b = Builder::new()?;
		let choice = b.import_gate("choice", selected.repeat(count)?)?;
		let phase = b.import_gate("phase", opaque.clone())?;
		let q = b.qubit("q", 1)?;
		let selector = b.qubit("selector", 1)?;
		b.call_gate(&choice, &[], &[q.clone(), selector], &[])?;
		b.call_gate(&phase, &[], &[q], &[])?;
		let invocation = Invocation::structured(
			b,
			&Captures::default(),
			SourceMap::default(),
			vec![],
			limits,
		)?;
		let ledger = BudgetLedger::new(OptimizationLimits::default());
		let original = path(&invocation);
		let publication = invocation.publication(&original)?;
		let input_cost = publication.admit(&ledger, 0)?;
		let baseline = ledger.usage().retained_bytes;
		drop(input_cost);
		let edited = publication.synthesize_rotations(request(&Proposal(vec![])), &ledger)?;
		// Each use executes the outside, zero, its inverse outside and one.
		// Each replacement has error at most 1/8. The opaque pi rotation stays.
		verify_eq!(edited.report.rotations.len(), 1)?;
		verify_eq!(
			edited.report.operator_error_bound(),
			Some(&std::ops::Div::div(
				crate::RBig::from(count),
				crate::RBig::from(2_u32)
			))
		)?;
		if count < 10 {
			for (item, uses) in [
				(
					&invocation,
					count.checked_mul(4).or_fail()?.checked_add(1).or_fail()?,
				),
				(&edited.invocation, 1),
			] {
				let mut backend = Turns::default();
				direct::run(
					item.verified().runnable().or_fail()?,
					&mut backend,
					&RunInputs::default(),
					InterpreterLimits::default(),
				)?;
				verify_eq!(backend.0.len(), uses)?;
				verify_eq!(
					backend.0.pop(),
					Some((std::f64::consts::PI.to_bits(), false, None))
				)?;
				let bits = 0.15_f64.to_bits();
				let group = [
					(bits, false, None),
					(bits, false, Some(false)),
					(bits, true, None),
					(bits, false, Some(true)),
				];
				verify_eq!(
					backend.0,
					group.repeat(uses.saturating_sub(1).checked_div(4).or_fail()?)
				)?;
			}
		}
		// The typed handle may elide its wrapper at one repetition.
		// Compare peak working memory above the admitted source.
		Ok((
			ledger.usage().peak_bytes.checked_sub(baseline).or_fail()?,
			ledger.usage().peak_bytes,
		))
	};
	check(0)?;
	let million = check(1_000_000)?;
	verify_eq!(check(1)?.0, million.0)?;
	verify_eq!(check(2)?, million)?;
	let mut runner = TestRunner::new_with_rng(
		Config {
			cases: 12,
			failure_persistence: None,
			..Default::default()
		},
		TestRng::deterministic_rng(RngAlgorithm::ChaCha),
	);
	runner.run(&(1usize..10), |count| {
		check(count)
			.map(|_| ())
			.map_err(|error| TestCaseError::fail(error.to_string()))
	})?;
	Ok(())
}

#[gtest]
fn a_signed_rotation_replays_including_phase_and_records_only_the_local_interface() -> Result<()> {
	use quest_language::vm::direct::{self, prepared::prepare_dispatch};
	let source = linked(
		"gate twist a,b,c { negctrl @ ctrl @ inv @ rz(1.5707963267948966) c,a,b; } qubit[4] q; negctrl @ twist q[3],q[0],q[1],q[2];",
	)?;
	let proposal = Proposal(vec![
		Operation {
			gate: M::W,
			targets: vec![],
			controls: vec![],
		},
		Operation {
			gate: M::Sdg,
			targets: vec![0],
			controls: vec![],
		},
	]);
	let mut pass = request(&proposal);
	pass.epsilon_per_rotation = 1e-8;
	let ledger = BudgetLedger::new(OptimizationLimits::default());
	let input = source
		.publication(&path(&source))?
		.synthesize_rotations(pass, &ledger)?;
	let [rotation] = input.report.rotations.as_slice() else {
		return fail!("one local rotation");
	};
	verify_eq!(rotation.outputs.len(), 21)?;
	verify_eq!(rotation.interface.len(), 3)?;
	let [proof] = input.evidence.as_slice() else {
		return fail!("one historical certificate");
	};
	verify_eq!(
		proof.scope,
		crate::EvidenceScope::HistoricalLocalCertificate
	)?;
	verify_eq!(proof.candidate.operations, proposal.0)?;
	verify_eq!(proof.epsilon_bits, 1e-8_f64.to_bits())?;
	let crate::EvidenceLocation::Structured {
		block,
		instruction,
		span,
		interface,
		outputs,
		input: before,
		output: after,
	} = &proof.location
	else {
		return fail!("structured proof");
	};
	verify_eq!(
		(*block, *instruction, *span),
		(rotation.occurrence.block, 0, rotation.occurrence.span)
	)?;
	verify_eq!(interface, &rotation.interface)?;
	verify_eq!(outputs, &rotation.outputs)?;
	verify_eq!(*before, source.verified().snapshot())?;
	verify_eq!(*after, input.invocation.verified().snapshot())?;
	let controls = vec![
		Control {
			qubit: 3,
			positive: false,
		},
		Control {
			qubit: 2,
			positive: false,
		},
		Control {
			qubit: 0,
			positive: true,
		},
	];
	let expected = Sequence {
		qubits: 4,
		operations: vec![
			Operation {
				gate: M::W,
				targets: vec![],
				controls: controls.clone(),
			},
			Operation {
				gate: M::Sdg,
				targets: vec![1],
				controls,
			},
		],
	};
	let limits = InterpreterLimits::default();
	let entry = input.invocation.verified().runnable().or_fail()?;
	let prepared = prepare_dispatch(entry, limits)?;
	let mut direct_trace = Replay::default();
	let mut prepared_trace = Replay::default();
	let result = direct::run(entry, &mut direct_trace, &RunInputs::default(), limits)?;
	verify_eq!(
		direct::run_prepared(
			entry,
			&prepared,
			&mut prepared_trace,
			&RunInputs::default(),
			limits
		)?,
		result
	)?;
	verify_eq!(direct_trace.0, prepared_trace.0)?;
	quest_math::verify_exact(
		&Sequence {
			qubits: 4,
			operations: direct_trace.0,
		},
		&expected,
		Limits::default(),
	)?;
	Ok(())
}

#[gtest]
fn longer_concrete_traces_spend_more_work_for_their_whole_program_bound() -> Result<()> {
	let check = |text, count: u32| -> Result<_> {
		let source = linked(text)?;
		let ledger = BudgetLedger::new(OptimizationLimits::default());
		let edit = source
			.publication(&path(&source))?
			.synthesize_rotations(request(&Proposal(vec![])), &ledger)?;
		verify_eq!(
			edit.report.operator_error_bound(),
			Some(&std::ops::Div::div(
				crate::RBig::from(count),
				crate::RBig::from(8u32)
			))
		)?;
		Ok(ledger.usage().work)
	};
	let short = check("qubit q; int n=0; while(n<2){ rz(0.0) q; n+=1; }", 2)?;
	let long = check("qubit q; int n=0; while(n<8){ rz(0.0) q; n+=1; }", 8)?;
	verify_gt!(long, short)
}

// Increasing the length of a single certified word must admit the larger
// verifier input. Equal-length cancellation pairs preserve the same target.
#[gtest]
fn growing_a_certified_word_preflights_the_complete_candidate() -> Result<()> {
	let source = linked("qubit q; rz(0.0) q;")?;
	let path = path(&source);
	let input = source.publication(&path)?;
	let ledger = BudgetLedger::new(OptimizationLimits::default());
	let x = Operation {
		gate: M::X,
		targets: vec![0],
		controls: vec![],
	};
	let run = |n| input.synthesize_rotations(request(&Proposal(vec![x.clone(); n])), &ledger);
	let small = run(2)?;
	let work = ledger.usage().work;
	let large = run(128)?;
	verify_eq!(large.report.rotations.first().or_fail()?.outputs.len(), 128)?;
	let extra = ledger.usage().work.checked_sub(work).or_fail()?;
	verify_ge!(extra, 128 * 128)?;
	verify_ne!(
		small.invocation.verified().snapshot(),
		large.invocation.verified().snapshot()
	)?;
	Ok(())
}

#[cfg(all(feature = "workers", target_os = "linux"))]
#[gtest]
fn a_bad_proposal_keeps_the_last_zx_result_dispatch_and_claim() -> Result<()> {
	use quest_language::vm::direct::{self, prepared::prepare_dispatch};
	use quest_optimizer_protocol::Outcome;
	let source = linked("qubit q; h q; h q; rz(0.15) q;")?;
	let (_dir, client) = super::zx::worker(Outcome::Candidate {
		sequence: Sequence {
			qubits: 1,
			operations: vec![],
		},
		engine: "fixture".into(),
		precision_bits: 0,
	})?;
	let ledger = BudgetLedger::new(OptimizationLimits::default());
	let pass = crate::StructuredZxPass {
		client: &client,
		seed: 17,
		limits: Limits::default(),
	};
	let selected = source
		.publication(&path(&source))?
		.optimize_zx(pass, &ledger)?;
	verify_eq!(selected.report.accepted.len(), 1)?;
	let entry = selected.invocation.verified().runnable().or_fail()?;
	let limits = InterpreterLimits::default();
	let prepared = prepare_dispatch(entry, limits)?;
	let original = selected.invocation.publication(&selected.provenance)?;
	let before = ledger.usage();
	let invalid = Proposal(vec![Operation {
		gate: M::X,
		targets: vec![0],
		controls: vec![],
	}]);
	let failed = original.synthesize_rotations(request(&invalid), &ledger);
	verify_true!(matches!(
		failed,
		Err(crate::StructuredWorkerError::Generator(_))
	))?;
	verify_gt!(ledger.usage().work, before.work)?;
	verify_eq!(ledger.usage().retained_bytes, before.retained_bytes)?;
	let mut trace = Turns::default();
	direct::run_prepared(entry, &prepared, &mut trace, &RunInputs::default(), limits)?;
	verify_eq!(trace.0, [(0.15_f64.to_bits(), false, None)])?;
	let recovered = original.synthesize_rotations(request(&Proposal(vec![])), &ledger)?;
	verify_eq!(selected.provenance.selected_steps().len(), 1)?;
	verify_eq!(recovered.provenance.selected_steps().len(), 2)?;
	verify_eq!(
		recovered.provenance.cumulative_error(),
		recovered.report.operator_error_bound()
	)?;
	verify_eq!(
		selected.report.claim().output(),
		recovered.report.claim().input()
	)?;
	drop((selected, recovered));
	verify_eq!(ledger.usage().retained_bytes, 0)
}

#[gtest]
fn a_matrix_or_channel_prohibits_a_global_bound_and_keeps_exact_angle_evidence() -> Result<()> {
	use crate::{Angle, Gate, MatrixPolicy, NumericalOperator, QuantumRegionBuilder};
	for channel in [false, true] {
		let mut builder = QuantumRegionBuilder::new(1, 0)?;
		let q = builder.qubit(0)?;
		builder.gate(Gate::Rz(Angle::pi(1, 16)?), &[q], &[])?;
		let diagonal = if channel { 1.0 } else { 2.0 };
		let matrix = faer::Mat::from_fn(2, 2, |i, j| {
			num_complex::Complex64::new(if i == j { diagonal } else { 0.0 }, 0.0)
		});
		let raw = NumericalOperator::from_view(&matrix, MatrixPolicy::default())?;
		if channel {
			builder.channel(vec![raw], &[q], 1e-12)?;
		} else {
			builder.numerical(raw, &[q], &[])?;
		}
		let (source, origin) = crate::ProgramBuilder::checked_region(builder.finish()?.bind(&[])?)?;
		let ledger = BudgetLedger::new(OptimizationLimits::default());
		let proposal = Proposal(vec![]);
		let mut pass = request(&proposal);
		pass.epsilon_per_rotation = 0.15;
		let result = source
			.publication(&path(&source))?
			.whole(&origin)?
			.synthesize_rotations(pass, &ledger)?;
		verify_eq!(result.report.claim().kind(), PassClaim::LocalCertified)?;
		verify_true!(result.report.operator_error_bound().is_none())?;
		verify_true!(result.provenance.cumulative_error().is_none())?;
		verify_true!(matches!(
			result.evidence.first().or_fail()?.target.angle,
			quest_math::AngleTarget::RationalPi { .. }
		))?;
	}
	Ok(())
}

#[gtest]
fn a_bounded_input_trace_certifies_a_word_too_long_to_retrace() -> Result<()> {
	let source = linked("qubit q; int n=0; while(n<1000){ rz(0.0) q; n+=1; }")?;
	let limits = OptimizationLimits::new(100_000, OptimizationLimits::default().max_bytes())?;
	let ledger = BudgetLedger::new(limits);
	// All input rotations are certified. Running the lowered circuit again
	// would cost at least 128,000 extra gates without refining the bound.
	let x = Operation {
		gate: M::X,
		targets: vec![0],
		controls: vec![],
	};
	let word = Proposal(vec![x; 128]);
	let selected = source
		.publication(&path(&source))?
		.synthesize_rotations(request(&word), &ledger)?;
	verify_eq!(
		selected.report.rotations.first().or_fail()?.outputs.len(),
		128
	)?;
	verify_eq!(
		selected.report.operator_error_bound(),
		Some(&crate::RBig::from(125u32))
	)?;
	Ok(())
}
