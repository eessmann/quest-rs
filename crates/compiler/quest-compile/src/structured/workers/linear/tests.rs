use super::synthesize_rotations;
use crate::{
	Constructed, GenerationError, OptimizerSnapshot, PassClaim, Program, RotationGenerator,
};
use googletest::prelude::*;
use quest_language::{
	GateKind as G,
	semantic::CompileLimits,
	ssa::{InstructionKind as K, VerifiedProgram},
	vm::{GateRequest, Interpreter, QuantumBackend, RunInputs},
};
use quest_math::{Control, Gate as M, Limits, Operation, Sequence};
use std::collections::BTreeMap;

fn compile(text: &str) -> Result<VerifiedProgram> {
	let source = Program::<Constructed>::parse(text, "workers.qasm")?.verify()?;
	Ok(source.ssa().clone())
}

#[derive(Default)]
struct Replay(Vec<Operation>);

impl QuantumBackend for Replay {
	type Error = std::io::Error;
	fn apply_gate(&mut self, request: GateRequest<'_>) -> std::io::Result<()> {
		let gate = match (request.gate, request.inverse) {
			(G::H, _) => M::H,
			(G::X | G::Cx, _) => M::X,
			(G::S, false) => M::S,
			(G::S, true) => M::Sdg,
			_ => return Err(std::io::Error::other("unexpected gate")),
		};
		self.0.push(Operation {
			gate,
			targets: request.targets.to_vec(),
			controls: request
				.controls
				.iter()
				.map(|c| Control {
					qubit: c.qubit,
					positive: c.positive,
				})
				.collect(),
		});
		Ok(())
	}

	fn measure(&mut self, _: usize) -> std::io::Result<bool> {
		Err(std::io::Error::other("unexpected measurement"))
	}

	fn reset(&mut self, _: usize) -> std::io::Result<()> {
		Err(std::io::Error::other("unexpected reset"))
	}

	fn barrier(&mut self, _: &[usize]) -> std::io::Result<()> {
		Ok(())
	}
}

fn replay(program: &VerifiedProgram, qubits: usize) -> Result<Sequence> {
	let mut backend = Replay::default();
	Interpreter::default().run(program, &mut backend, &RunInputs::default(), &[])?;
	Ok(Sequence {
		qubits,
		operations: backend.0,
	})
}

// Rz(-pi/2) = omega S-dagger. Dropping omega changes the relative phase.
struct Proposal(Vec<Operation>);

impl RotationGenerator for Proposal {
	fn synthesize_rotation(
		&self,
		target: &quest_math::Target,
		epsilon: f64,
		_: u64,
		limits: Limits,
	) -> std::result::Result<quest_math::ApproxCertificate, GenerationError> {
		Ok(quest_math::certify_rotation(
			&Sequence {
				qubits: 1,
				operations: self.0.clone(),
			},
			target,
			epsilon.to_bits(),
			limits,
		)?)
	}
}

#[gtest]
fn controlled_rotation_records_the_target_first_and_keeps_the_scalar_phase() -> Result<()> {
	let source =
		compile("qubit[3] q; negctrl @ ctrl @ inv @ rz(1.5707963267948966) q[2], q[0], q[1];")?;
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
	let (candidate, report) = synthesize_rotations(
		&source,
		&[],
		&BTreeMap::new(),
		&proposal,
		1e-8,
		17,
		Limits::default(),
	)?;
	verify_eq!(report.claim.kind(), PassClaim::GlobalCertified)?;
	verify_eq!(
		report.claim.input(),
		OptimizerSnapshot::Structured(source.snapshot())
	)?;
	verify_eq!(
		report.claim.output(),
		OptimizerSnapshot::Structured(candidate.snapshot())
	)?;
	let [rotation] = report.rotations.as_slice() else {
		return fail!("expected a single certified rotation");
	};
	verify_eq!(rotation.seed, 17)?;
	verify_eq!(
		rotation.certificate.base().candidate().operations,
		proposal.0
	)?;
	let block = source.blocks().first().or_fail()?;
	let (index, op) = block
		.instructions
		.iter()
		.enumerate()
		.find(|(_, op)| matches!(op.kind, K::Gate { .. }))
		.or_fail()?;
	let location = &rotation.occurrence;
	verify_eq!(
		(location.block, location.instruction, location.span),
		(block.id, index, op.span)
	)?;
	let slot = source.slots().first().or_fail()?.id;
	verify_eq!(rotation.interface, vec![(slot, 1), (slot, 2), (slot, 0)])?;
	let checked = candidate
		.into_unverified()
		.verify(CompileLimits::default())?;
	let mut ids = Vec::new();
	for op in checked
		.blocks()
		.iter()
		.flat_map(|b| &b.instructions)
		.filter(|op| matches!(op.kind, K::Gate { .. }))
	{
		let [negative, positive, target] = op.linear_results.as_slice() else {
			return fail!("expected both signed controls and the target");
		};
		ids.extend([target.id, negative.id, positive.id]);
	}
	verify_eq!(ids.len(), 21)?;
	verify_eq!(rotation.outputs, ids)?;
	let controls = vec![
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
		qubits: 3,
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
	quest_math::verify_exact(&replay(&checked, 3)?, &expected, Limits::default())?;
	Ok(())
}

#[gtest]
fn synthesis_bounds_calls_and_exclusive_paths_but_keeps_unproved_counts_local() -> Result<()> {
	for (text, count) in [
		(
			"gate turn q { rz(0.0) q; } qubit q; int n=0; while(n<3){pow(2) @ turn q; n+=1;}",
			Some(6_u32),
		),
		(
			"qubit q; input bool choice; if(choice){rx(0.0) q;}else{ry(0.0) q; rz(0.0) q;}",
			Some(2),
		),
		(
			"gate turn q { rz(0.16) q; } qubit[2] q; input bool choice; if(choice){turn q;}",
			Some(2),
		),
		(
			"gate turn q { rz(0.15) q; } qubit[4] c; qubit q; input bool choice; if(choice){negctrl @ turn c,q;}",
			Some(4),
		),
		(
			"gate turn q { rz(0.15) q; } qubit[3] c; qubit[3] q; input bool choice; if(choice){ctrl @ turn c,q;}",
			Some(3),
		),
		(
			"gate turn q { rz(0.15) q; } gate twice a { turn a; turn a; }
			 def apply(qubit[3] data) { twice data; }
			 qubit[3] q; input bool choice; if(choice){apply(q);}else{turn q[0];}",
			Some(6),
		),
		(
			"gate turn q { rz(0.15) q; } qubit[2] q; input int count; pow(count) @ turn q;",
			None,
		),
		(
			include_str!("../../../../tests/fixtures/broadcast_count_overflow.qasm"),
			None,
		),
		(
			"qubit q; input int count; int n=0; while(n<count){rz(0.0) q; n+=1;}",
			None,
		),
		("qubit q; bit result = measure q; rx(0.0) q;", None),
		("qubit q; reset q; ry(0.0) q;", None),
	] {
		let source = Program::<Constructed>::parse(text, "workers.qasm")?.verify()?;
		let input = source.ssa().snapshot();
		let (candidate, report) =
			source.synthesize_rotations(&Proposal(vec![]), 0.125, 19, Limits::default())?;
		verify_eq!(report.claim().input(), OptimizerSnapshot::Structured(input))?;
		verify_eq!(
			report.claim().output(),
			OptimizerSnapshot::Structured(candidate.ssa().snapshot())
		)?;
		let expected =
			count.map(|n| std::ops::Div::div(quest_math::RBig::from(n), quest_math::RBig::from(8)));
		routines::check_bound(text, expected.as_ref())?;
		verify_eq!(report.operator_error_bound(), expected.as_ref())
			.with_failure_message(|| text.to_owned())?;
		verify_eq!(
			report.claim().kind(),
			if count.is_some() {
				PassClaim::GlobalCertified
			} else {
				PassClaim::LocalCertified
			}
		)?;
		verify_false!(report.rotations.is_empty())?;
		for (offset, rotation) in report.rotations.iter().enumerate() {
			verify_eq!(rotation.seed, 19_u64.saturating_add(u64::try_from(offset)?))?;
			verify_true!(rotation.outputs.is_empty())?;
		}
		let checked = candidate
			.ssa()
			.program()
			.clone()
			.verify(CompileLimits::default())?;
		verify_false!(
			checked
				.blocks()
				.iter()
				.flat_map(|b| &b.instructions)
				.any(|op| matches!(op.kind, K::Gate { .. }))
		)?;
	}
	Ok(())
}

#[cfg(all(feature = "workers", target_os = "linux"))]
mod zx {
	use super::super::optimize_zx;
	use super::*;
	use crate::optimizer::{Client, WorkerLimits};
	use quest_optimizer_protocol::{Outcome, ResponseEnvelope, VERSION};
	use std::{fs, os::unix::fs::PermissionsExt};

	pub(super) fn worker(outcome: Outcome) -> Result<(tempfile::TempDir, Client)> {
		let dir = tempfile::tempdir()?;
		let path = dir.path().join("worker");
		let response = serde_json::to_string(&ResponseEnvelope {
			version: VERSION,
			seed: 17,
			outcome,
		})?;
		fs::write(
			&path,
			format!("#!/bin/sh\ncat >/dev/null\nprintf '%s' '{response}'\n"),
		)?;
		fs::set_permissions(&path, fs::Permissions::from_mode(0o700))?;
		Ok((dir, Client::new(path, WorkerLimits::default())?))
	}

	#[gtest]
	fn zx_keeps_first_encounter_order_even_when_the_replacement_reverses_it() -> Result<()> {
		let source = compile("qubit[3] q; h q[1]; h q[1]; cx q[2],q[1];")?;
		let sequence = Sequence {
			qubits: 2,
			operations: vec![Operation {
				gate: M::Cx,
				targets: vec![1, 0],
				controls: vec![],
			}],
		};
		let (_dir, client) = worker(Outcome::Candidate {
			sequence: sequence.clone(),
			engine: "fixture".into(),
			precision_bits: 0,
		})?;
		let (candidate, report) = optimize_zx(source.clone(), &[], &client, 17, Limits::default())?;
		verify_eq!(report.claim.kind(), PassClaim::ExactReplayed)?;
		verify_eq!(
			report.claim.input(),
			OptimizerSnapshot::Structured(source.snapshot())
		)?;
		verify_eq!(
			report.claim.output(),
			OptimizerSnapshot::Structured(candidate.snapshot())
		)?;
		verify_true!(report.skipped.is_empty())?;
		let [proof] = report.accepted.as_slice() else {
			return fail!("expected one ZX rewrite");
		};
		verify_eq!(proof.certificate.candidate(), &sequence)?;
		verify_eq!(proof.seed, 17)?;
		let slot = source.slots().first().or_fail()?.id;
		verify_eq!(proof.interface, vec![(slot, 1), (slot, 2)])?;
		let block = source.blocks().first().or_fail()?;
		let original = block
			.instructions
			.iter()
			.enumerate()
			.filter(|(_, op)| matches!(op.kind, K::Gate { .. }))
			.map(|(i, op)| (block.id, i, op.span))
			.collect::<Vec<_>>();
		verify_eq!(
			proof
				.occurrences
				.iter()
				.map(|o| (o.block, o.instruction, o.span))
				.collect::<Vec<_>>(),
			original
		)?;
		let checked = candidate
			.into_unverified()
			.verify(CompileLimits::default())?;
		let gate = checked
			.blocks()
			.iter()
			.flat_map(|b| &b.instructions)
			.find(|op| matches!(op.kind, K::Gate { .. }))
			.or_fail()?;
		let [control, target] = gate.linear_results.as_slice() else {
			return fail!("expected a controlled gate");
		};
		verify_eq!(proof.outputs, vec![target.id, control.id])?;
		quest_math::verify_exact(
			&replay(&source, 3)?,
			&replay(&checked, 3)?,
			Limits::default(),
		)?;
		Ok(())
	}

	#[gtest]
	fn zx_counts_the_restored_scalar_word_before_acceptance() -> Result<()> {
		let (_dir, client) = worker(Outcome::Candidate {
			sequence: Sequence {
				qubits: 1,
				operations: vec![],
			},
			engine: "fixture".into(),
			precision_bits: 0,
		})?;
		let scalar = compile("qubit q; h q; s q; h q; s q; h q; s q;")?;
		let (same, report) = optimize_zx(scalar.clone(), &[], &client, 17, Limits::default())?;
		verify_eq!(same, scalar)?;
		verify_eq!(report.claim.kind(), PassClaim::Unchanged)?;
		verify_true!(
			report
				.skipped
				.first()
				.or_fail()?
				.reason
				.contains("logical gate count")
		)?;

		let longer = compile("qubit q; h q; s q; h q; s q; h q; s q; h q; h q;")?;
		let (candidate, report) = optimize_zx(longer, &[], &client, 17, Limits::default())?;
		verify_eq!(report.accepted.first().or_fail()?.outputs.len(), 6)?;
		quest_math::verify_exact(
			&replay(&scalar, 1)?,
			&replay(&candidate, 1)?,
			Limits::default(),
		)?;
		Ok(())
	}

	#[gtest]
	fn zx_reports_declines_failed_phase_checks_and_exhaustion_without_changing_the_snapshot()
	-> Result<()> {
		let source = compile("qubit q; h q; barrier q; h q;")?;
		for outcome in [
			Outcome::Failure {
				code: "declined".into(),
				message: "unsupported".into(),
			},
			Outcome::Candidate {
				sequence: Sequence {
					qubits: 1,
					operations: vec![],
				},
				engine: "untrusted".into(),
				precision_bits: 0,
			},
		] {
			let expected = if matches!(outcome, Outcome::Failure { .. }) {
				"declined"
			} else {
				"verification"
			};
			let (_dir, client) = worker(outcome)?;
			let (candidate, report) =
				optimize_zx(source.clone(), &[], &client, 17, Limits::default())?;
			verify_eq!(candidate, source)?;
			verify_eq!(report.claim.kind(), PassClaim::Unchanged)?;
			verify_true!(report.accepted.is_empty())?;
			verify_eq!(report.skipped.len(), 2)?;
			verify_true!(report.skipped.first().or_fail()?.reason.contains(expected))?;
			for skip in report.skipped {
				verify_eq!(skip.occurrences.len(), 1)?;
				verify_false!(skip.reason.is_empty())?;
			}
		}
		let client = Client::new("/missing-quest-worker", WorkerLimits::default())?;
		let mut builder = crate::ProgramBuilder::new()?;
		let q = builder.qubit("q", 1)?;
		for _ in 0..16_385 {
			builder.gate(G::H, &[], std::slice::from_ref(&q))?;
		}

		let large = builder.finish()?.verify()?.ssa().clone();
		let snapshot = large.snapshot();
		let (candidate, report) = optimize_zx(large, &[], &client, 17, Limits::default())?;
		verify_eq!(candidate.snapshot(), snapshot)?;
		let [skip] = report.skipped.as_slice() else {
			return fail!("expected input exhaustion");
		};
		verify_true!(skip.occurrences.is_empty())?;
		verify_true!(skip.reason.contains("worker IR storage"))?;
		Ok(())
	}
}

#[gtest]
fn synthesis_rejects_runtime_selections_and_seed_exhaustion_before_publication() -> Result<()> {
	use super::StructuredWorkerError;
	let source = compile("input int index; qubit[2] q; rz(0.0) q[index];")?;
	let run = |program: &VerifiedProgram| {
		synthesize_rotations(
			program,
			&[],
			&BTreeMap::new(),
			&Proposal(vec![]),
			0.125,
			u64::MAX,
			Limits::default(),
		)
	};
	let Err(StructuredWorkerError::Unbound(location)) = run(&source) else {
		return fail!("expected an unresolved rotation");
	};
	let block = source.blocks().get(location.block.index()).or_fail()?;
	let item = block.instructions.get(location.instruction).or_fail()?;
	verify_eq!(item.span, location.span)?;
	verify_true!(matches!(item.kind, K::Gate { gate: G::Rz, .. }))?;
	let pair = compile("qubit q; rx(0.0) q; ry(0.0) q;")?;
	let error = run(&pair).err().or_fail()?;
	verify_true!(error.to_string().contains("worker seed"))?;
	let no_rotation = compile("qubit q; h q;")?;
	let (unchanged, report) = run(&no_rotation)?;
	verify_eq!(unchanged, no_rotation)?;
	verify_eq!(report.claim.kind(), PassClaim::Unchanged)?;
	Ok(())
}

#[cfg(feature = "synthesis")]
#[gtest]
fn native_synthesis_preserves_the_exact_capture_and_propagates_cancellation() -> Result<()> {
	use crate::{
		Angle, CancellationToken, Gate, NativeSynthesis, QuantumRegionBuilder, SynthesisError,
		SynthesisOptions,
	};
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	builder.gate(Gate::Rz(Angle::pi(0, 1)?), &[builder.qubit(0)?], &[])?;
	let input = Program::from_bound_region(builder.finish()?.bind(&[])?)?.verify()?;

	let source = input.ssa().clone();
	let run = |client: &NativeSynthesis| {
		synthesize_rotations(
			&source,
			input.captures(),
			input.exact_captures(),
			client,
			0.1,
			42,
			Limits::default(),
		)
	};
	let (_, report) = run(&NativeSynthesis::default())?;
	let proof = report.rotations.first().or_fail()?;
	verify_true!(matches!(
		proof.certificate.base().target().angle,
		quest_math::AngleTarget::RationalPi { .. }
	))?;
	let cancellation = CancellationToken::default();
	cancellation.cancel();
	let client = NativeSynthesis::new(SynthesisOptions {
		cancellation: Some(cancellation),
		..SynthesisOptions::default()
	});
	verify_true!(matches!(
		run(&client),
		Err(super::StructuredWorkerError::Generator(
			GenerationError::Native(SynthesisError::Cancelled)
		))
	))?;
	Ok(())
}

mod routines;
