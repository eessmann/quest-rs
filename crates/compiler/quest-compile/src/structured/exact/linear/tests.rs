use super::optimize;
use crate::{Constructed, OptimizerSnapshot, PassClaim, Program, StructuredQuantumOptions};
use googletest::prelude::*;
use quest_language::{
	semantic::CompileLimits,
	ssa::linear::{InstructionKind as K, VerifiedProgram},
};

fn compile(text: &str) -> Result<VerifiedProgram> {
	let limits = CompileLimits::default();
	let source = Program::<Constructed>::parse(text, "exact.qasm")?.verify()?;
	Ok(source.ssa().clone().into_linear(limits)?.verify(limits)?)
}

#[gtest]
fn cancellation_reports_the_input_snapshot_and_no_new_results() -> Result<()> {
	let source = compile("qubit[3] q; cx q[2],q[0]; cx q[2],q[0];")?;
	let original = source.clone();
	let (result, report) = optimize(&source, StructuredQuantumOptions::default())?;
	verify_eq!(&source, &original)?;
	verify_eq!(report.summary.before_gates, 2)?;
	verify_eq!(report.summary.after_gates, 0)?;
	verify_eq!(report.summary.inverse_pairs, 1)?;
	verify_eq!(report.summary.claim().kind(), PassClaim::ExactAlgebra)?;
	verify_eq!(
		report.summary.claim().input(),
		OptimizerSnapshot::Structured(source.snapshot())
	)?;
	verify_eq!(
		report.summary.claim().output(),
		OptimizerSnapshot::Structured(result.snapshot())
	)?;
	verify_ne!(source.snapshot(), result.snapshot())?;
	let [change] = report.rewrites.as_slice() else {
		return fail!("expected one deletion");
	};
	verify_true!(change.outputs.is_empty())?;
	let block = source.blocks().first().or_fail()?;
	let positions = block
		.instructions
		.iter()
		.enumerate()
		.filter(|(_, op)| matches!(op.kind, K::Gate { .. }))
		.map(|(i, op)| (block.id, i, op.span))
		.collect::<Vec<_>>();
	verify_eq!(
		change
			.inputs
			.iter()
			.map(|input| (input.block, input.instruction, input.span))
			.collect::<Vec<_>>(),
		positions
	)?;
	let checked = result.into_unverified().verify(CompileLimits::default())?;
	verify_false!(
		checked
			.blocks()
			.iter()
			.flat_map(|b| &b.instructions)
			.any(|op| matches!(op.kind, K::Gate { .. }))
	)
}

#[derive(Default)]
struct Exact(Vec<quest_math::Operation>);

impl quest_language::vm::QuantumBackend for Exact {
	type Error = std::io::Error;
	fn apply_gate(&mut self, req: quest_language::vm::GateRequest<'_>) -> std::io::Result<()> {
		use quest_language::GateKind as G;
		use quest_math::Gate as M;
		let gate = match (req.gate, req.inverse) {
			(G::H, _) => M::H,
			(G::X | G::Cx | G::Ccx, _) => M::X,
			(G::T, false) => M::T,
			(G::S, false) => M::S,
			_ => return Err(std::io::Error::other("unsupported exact gate")),
		};
		self.0.push(quest_math::Operation {
			gate,
			targets: req.targets.to_vec(),
			controls: req
				.controls
				.iter()
				.map(|c| quest_math::Control {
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

fn execute(
	program: &VerifiedProgram,
	qubits: usize,
) -> Result<(quest_math::Sequence, quest_language::vm::RunOutput)> {
	use quest_language::vm::{RunInputs, linear::Interpreter};
	let mut backend = Exact::default();
	let output = Interpreter::default().run(program, &mut backend, &RunInputs::default(), &[])?;
	Ok((
		quest_math::Sequence {
			qubits,
			operations: backend.0,
		},
		output,
	))
}

#[gtest]
fn parity_emits_the_proven_scalar_word_with_every_intermediate_result() -> Result<()> {
	// Nine copies of X T X T have scalar omega^9 = omega.
	let source = compile(
		"qubit q;
        x q; t q; x q; t q; x q; t q; x q; t q; x q; t q; x q; t q;
        x q; t q; x q; t q; x q; t q; x q; t q; x q; t q; x q; t q;
        x q; t q; x q; t q; x q; t q; x q; t q; x q; t q; x q; t q;",
	)?;
	let (result, report) = optimize(&source, StructuredQuantumOptions::default())?;
	verify_eq!(report.summary.after_gates, 6)?;
	verify_eq!(report.summary.resynthesized_windows, 1)?;
	verify_eq!(report.rewrites.first().or_fail()?.outputs.len(), 6)?;
	let scalar = quest_math::Sequence {
		qubits: 1,
		operations: vec![quest_math::Operation {
			gate: quest_math::Gate::W,
			controls: vec![],
			targets: vec![],
		}],
	};
	for program in [&source, &result] {
		quest_math::verify_exact(
			&execute(program, 1)?.0,
			&scalar,
			quest_math::Limits::default(),
		)?;
	}
	Ok(())
}

#[gtest]
fn unresolved_effectful_or_nonexclusive_operands_bound_exact_windows() -> Result<()> {
	let source = compile(
		"def turn(qubit a) { x a; } qubit[2] q; input int index;
        h q[index]; h q[index]; x q; x q; pow(2) @ h q[0]; pow(2) @ h q[0];
        h q[0]; barrier q; h q[0]; turn(q[1]); h q[0]; bit b=measure q[0];
        h q[0]; reset q[1]; h q[0]; int n=1/index; h q[0];",
	)?;
	let (result, report) = optimize(&source, StructuredQuantumOptions::default())?;
	verify_eq!(report.summary.before_gates, 13)?;
	verify_eq!(report.summary.after_gates, 13)?;
	verify_eq!(report.summary.claim().kind(), PassClaim::Unchanged)?;
	verify_true!(report.rewrites.is_empty())?;
	verify_eq!(result, source)
}

#[gtest]
fn cnot_replay_reports_both_fresh_results_in_operand_order() -> Result<()> {
	let source = compile("qubit[3] q; cx q[2],q[1]; cx q[1],q[0]; cx q[2],q[1]; cx q[1],q[0];")?;
	let (result, report) = optimize(
		&source,
		StructuredQuantumOptions {
			parity: false,
			..StructuredQuantumOptions::default()
		},
	)?;
	verify_eq!(report.summary.after_gates, 1)?;
	verify_eq!(report.summary.claim().kind(), PassClaim::ExactReplayed)?;
	let change = report.rewrites.first().or_fail()?;
	let gate = result
		.blocks()
		.iter()
		.flat_map(|b| &b.instructions)
		.find(|op| matches!(op.kind, K::Gate { .. }))
		.or_fail()?;
	verify_eq!(change.outputs.len(), 2)?;
	verify_eq!(
		&change.outputs,
		&gate.linear_definitions().collect::<Vec<_>>()
	)?;
	quest_math::verify_exact(
		&execute(&source, 3)?.0,
		&execute(&result, 3)?.0,
		quest_math::Limits::default(),
	)?;
	Ok(())
}

#[gtest]
fn scanning_proofs_and_reverification_share_the_request_limits() -> Result<()> {
	let source = compile("qubit q; h q; h q;")?;
	let limits = StructuredQuantumOptions::default();
	let (_, report) = optimize(&source, limits)?;
	let work = report.summary.work;
	optimize(&source, StructuredQuantumOptions { work, ..limits })?;
	for short in [
		StructuredQuantumOptions {
			work: work.saturating_sub(1),
			..limits
		},
		StructuredQuantumOptions {
			storage_bytes: 0,
			..limits
		},
		StructuredQuantumOptions {
			compile: CompileLimits {
				blocks: 0,
				..limits.compile
			},
			..limits
		},
		StructuredQuantumOptions {
			linear: crate::LinearOptions {
				max_window_operations: 0,
				..limits.linear
			},
			..limits
		},
	] {
		verify_true!(optimize(&source, short).is_err())?;
	}
	let (same, report) = optimize(
		&source,
		StructuredQuantumOptions {
			linear: crate::LinearOptions {
				max_window_operations: 1,
				..limits.linear
			},
			..limits
		},
	)?;
	verify_eq!(report.summary.windows, 2)?;
	verify_eq!(same, source)
}

#[gtest]
fn straight_chain_cancels_endpoints_after_a_local_shortening_without_transient_ids() -> Result<()> {
	let source = compile("qubit q; x q; x q; h q; if(true) {} h q;")?;
	let (result, report) = optimize(&source, StructuredQuantumOptions::default())?;
	verify_eq!(report.summary.inverse_pairs, 2)?;
	verify_eq!(report.summary.after_gates, 0)?;
	verify_eq!(result.blocks().len(), source.blocks().len())?;
	verify_true!(report.rewrites.iter().all(|r| r.outputs.is_empty()))?;
	let originals = source
		.blocks()
		.iter()
		.flat_map(|b| {
			b.instructions
				.iter()
				.enumerate()
				.filter(|(_, op)| matches!(op.kind, K::Gate { .. }))
				.map(|(i, op)| (b.id, i, op.span))
		})
		.collect::<Vec<_>>();
	verify_eq!(
		report
			.rewrites
			.iter()
			.flat_map(|r| &r.inputs)
			.map(|o| (o.block, o.instruction, o.span))
			.collect::<Vec<_>>(),
		originals
	)?;
	quest_math::verify_exact(
		&execute(&source, 1)?.0,
		&execute(&result, 1)?.0,
		quest_math::Limits::default(),
	)?;
	Ok(())
}

#[gtest]
fn chain_compares_the_normalized_adjoint_after_phase_folding() -> Result<()> {
	let source = compile("qubit q; t q; t q; t q; t q; t q; t q; if(true) {} s q;")?;
	let (result, report) = optimize(&source, StructuredQuantumOptions::default())?;
	verify_eq!(report.summary.resynthesized_windows, 1)?;
	verify_eq!(report.summary.after_gates, 0)?;
	verify_eq!(report.rewrites.len(), 1)?;
	quest_math::verify_exact(
		&execute(&source, 1)?.0,
		&execute(&result, 1)?.0,
		quest_math::Limits::default(),
	)?;
	Ok(())
}

#[gtest]
fn scalar_parameter_and_disjoint_loop_cancellations_preserve_signed_controls_and_outputs()
-> Result<()> {
	let source = compile(
		"def twice(qubit a) { h a; h a; } qubit[4] q; output int i=0;
        twice(q[1]); while(i<3) { h q[3]; negctrl @ cx q[2],q[0],q[1]; h q[3]; i+=1; }",
	)?;
	let (result, report) = optimize(&source, StructuredQuantumOptions::default())?;
	verify_eq!(report.summary.before_gates, 5)?;
	verify_eq!(report.summary.after_gates, 1)?;
	verify_eq!(report.summary.inverse_pairs, 2)?;
	verify_eq!(
		report
			.rewrites
			.iter()
			.map(|r| r.outputs.len())
			.sum::<usize>(),
		3
	)?;
	let (before, original_output) = execute(&source, 4)?;
	let (after, output) = execute(&result, 4)?;
	verify_eq!(original_output.outputs, output.outputs)?;
	quest_math::verify_exact(&before, &after, quest_math::Limits::default())?;
	Ok(())
}

#[gtest]
fn cancellation_requires_matching_angle_bits_and_control_polarity_and_keeps_scalar_phase()
-> Result<()> {
	use quest_language::{
		GateKind as G,
		vm::{GateRequest, QuantumBackend, RunInputs, linear::Interpreter},
	};
	#[derive(Default)]
	struct Angles(Vec<Action>);
	type Action = (G, u64, bool, Vec<bool>);
	impl QuantumBackend for Angles {
		type Error = std::io::Error;
		fn apply_gate(&mut self, req: GateRequest<'_>) -> std::io::Result<()> {
			let [angle] = req.parameters else {
				return Err(std::io::Error::other("missing angle"));
			};
			self.0.push((
				req.gate,
				angle.to_bits(),
				req.inverse,
				req.controls.iter().map(|c| c.positive).collect(),
			));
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
	let source = compile(
		"qubit q; gphase(0.125); rx(0.5) q; inv @ rx(0.5) q;
        ctrl @ gphase(0.25) q; negctrl @ inv @ gphase(0.25) q;
        rz(0.25) q; inv @ rz(0.25000000000000006) q;",
	)?;
	let (result, report) = optimize(&source, StructuredQuantumOptions::default())?;
	verify_eq!(report.summary.after_gates, 5)?;
	verify_eq!(report.rewrites.first().or_fail()?.outputs.len(), 4)?;
	let mut backend = Angles::default();
	Interpreter::default().run(&result, &mut backend, &RunInputs::default(), &[])?;
	verify_eq!(
		backend.0,
		vec![
			(G::GlobalPhase, 0.125_f64.to_bits(), false, vec![]),
			(G::GlobalPhase, 0.25_f64.to_bits(), false, vec![true]),
			(G::GlobalPhase, 0.25_f64.to_bits(), true, vec![false]),
			(G::Rz, 0.25_f64.to_bits(), false, vec![]),
			(G::Rz, 0.25_f64.next_up().to_bits(), true, vec![]),
		]
	)
}

#[gtest]
fn joins_and_loop_backedges_do_not_authorize_inverse_deletion() -> Result<()> {
	for text in [
		"input bool flag; qubit q; if(flag) { h q; } h q;",
		"qubit q; int n=2; while(n>0) { h q; n-=1; } h q;",
	] {
		let source = compile(text)?;
		let (result, report) = optimize(&source, StructuredQuantumOptions::default())?;
		verify_eq!(report.summary.before_gates, 2)?;
		verify_eq!(report.summary.after_gates, 2)?;
		verify_eq!(result, source)?;
	}
	Ok(())
}
