use crate::{
	SourceId, SourceSnapshot,
	semantic::{CompileLimits, admit},
	ssa::{
		self,
		linear::{InstructionKind as K, Program},
	},
	syntax::parse_source,
};
use googletest::prelude::*;

fn lower(text: &str) -> Result<ssa::VerifiedProgram> {
	let source = SourceSnapshot::new(SourceId::new(1), "promotion", text);
	Ok(admit(parse_source(&source)?, CompileLimits::default())?.into_ssa()?)
}

fn verified(draft: ssa::VerifiedProgram) -> Result<Program> {
	let limits = CompileLimits::default();
	Ok(draft.into_linear(limits)?.verify(limits)?.into_unverified())
}

fn promote(text: &str) -> Result<Program> {
	verified(lower(text)?)
}

#[gtest]
fn independent_elements_feed_a_two_result_gate_without_memory_dependencies() -> Result<()> {
	let program = promote("qubit[64] q; h q[3]; x q[63]; cx q[3], q[63]; z q[3];")?;
	let block = program.blocks.first().or_fail()?;
	let gates = block
		.instructions
		.iter()
		.filter(|inst| matches!(inst.kind, K::Gate { .. }))
		.collect::<Vec<_>>();
	let [h, x, cx, z] = gates.as_slice() else {
		return fail!("expected four gates");
	};
	for gate in &gates {
		verify_eq!(gate.kind.memory(), None)?;
		verify_eq!(gate.order, None)?;
		verify_true!(gate.results.is_empty())?;
	}
	verify_false!(
		x.linear_uses()
			.any(|id| h.linear_definitions().any(|prev| prev == id))
	)?;
	verify_eq!(
		&cx.linear_operands,
		&vec![
			h.linear_results.first().or_fail()?.id,
			x.linear_results.first().or_fail()?.id
		]
	)?;
	verify_eq!(cx.linear_results.len(), 2)?;
	verify_eq!(
		z.linear_operands.as_slice(),
		&[cx.linear_results.first().or_fail()?.id]
	)?;
	let memory = block.arguments.first().or_fail()?.id;
	verify_eq!(block.terminator, Some(ssa::Terminator::End { memory }))
}

#[gtest]
fn branch_and_pass_through_preserve_classical_interfaces_and_live_whole_registers() -> Result<()> {
	let draft = lower(
		"input bool choose; qubit c; qubit[4] q; if (choose) { negctrl @ x c, q; } barrier; output bit[4] bits = measure q; reset c;",
	)?;
	let program = verified(draft.clone())?;
	verify_eq!(program.regions, draft.regions())?;
	verify_eq!(program.slots, draft.slots())?;
	let mut pass_through = false;
	for (block, original) in program.blocks.iter().zip(draft.blocks()) {
		verify_eq!(block.arguments, original.arguments)?;
		verify_eq!(block.predecessors, original.predecessors)?;
		verify_eq!(block.linear_outputs.len(), 3)?;
		if block.instructions.is_empty() {
			verify_eq!(
				block.linear_outputs,
				block
					.linear_arguments
					.iter()
					.map(|v| v.id)
					.collect::<Vec<_>>()
			)?;
			pass_through = true;
		}
		let mut memory = block.arguments.first().or_fail()?.id;
		let mut order = block.linear_arguments.last().or_fail()?.id;
		for op in &block.instructions {
			if let Some(input) = op.kind.memory() {
				verify_eq!(input, memory)?;
			}
			if let Some(output) = op.results.last().filter(|v| v.ty == ssa::Type::Memory) {
				memory = output.id;
			}
			match &op.kind {
				K::Gate { modifiers, .. } => {
					verify_eq!(
						modifiers,
						&vec![ssa::GateModifier::Control {
							positive: false,
							count: 1
						}]
					)?;
					verify_eq!(op.linear_results.len(), 2)?;
				}
				K::Barrier { all } => {
					verify_true!(*all)?;
					verify_eq!(op.linear_operands.len(), 2)?;
				}
				K::Input { .. } | K::Measure | K::Reset | K::Store { .. } => {
					let step = op.order.or_fail()?;
					verify_eq!(step.input, order)?;
					order = step.output;
				}
				_ => {}
			}
		}
		verify_eq!(block.linear_outputs.last(), Some(&order))?;
		for (edge, outputs) in block.successors() {
			verify_eq!(edge.arguments.first(), Some(&memory))?;
			verify_eq!(outputs, block.linear_outputs.as_slice())?;
		}
		if let Some(ssa::Terminator::End { memory: last }) = block.terminator {
			verify_eq!(last, memory)?;
		}
	}
	verify_true!(pass_through)
}

#[gtest]
fn one_check_keeps_zero_power_and_all_bounds_across_slots_before_distinctness() -> Result<()> {
	use crate::ssa::linear::Check;
	let program = promote(
		"input int i; input int j; qubit[2] q; qubit[3] r; let a = q[i]; pow(0) @ ccx q[1], a[0], r[j]; barrier q[1], q[1];",
	)?;
	let block = program.blocks.first().or_fail()?;
	let groups = block
		.instructions
		.iter()
		.filter_map(|op| match &op.kind {
			K::CheckedTake { checks } => Some((op, checks.as_slice())),
			_ => None,
		})
		.collect::<Vec<_>>();
	let [
		(
			take,
			[
				Check::Power(_),
				Check::Selection { register: 0, .. },
				Check::Selection {
					register: 0,
					indices,
				},
				Check::Selection { register: 1, .. },
			],
		),
		(
			barrier,
			[
				Check::Selection { register: 0, .. },
				Check::Selection { register: 0, .. },
			],
		),
	] = groups.as_slice()
	else {
		return fail!("missing operation-wide checks for a zero power or duplicate barrier");
	};
	verify_eq!(indices.len(), 2)?;
	verify_eq!(take.linear_operands.len(), 2)?;
	verify_eq!(take.linear_results.len(), 5)?;
	verify_eq!(take.order.or_fail()?.output, barrier.order.or_fail()?.input)?;
	let gate = block
		.instructions
		.iter()
		.find(|op| matches!(op.kind, K::Gate { .. }))
		.or_fail()?;
	verify_eq!(take.span, gate.span)?;
	verify_eq!(
		gate.linear_operands,
		take.linear_results
			.iter()
			.skip(2)
			.map(|v| v.id)
			.collect::<Vec<_>>()
	)
}

#[gtest]
fn calls_interleave_classical_and_quantum_bounds_then_check_powers_and_controls() -> Result<()> {
	use crate::ssa::linear::Check::{Power, Reference, Selection};
	let program = promote(
		"def check(qubit a, qubit b, mutable array[int,2] row, qubit c) {
            reset c;
            row[0] = 1;
        }
        gate pair a,b { cx a,b; }
        input int i; input int j; input int k;
        qubit[3] q; qubit[4] r; array[int,2,2] values = {{0,1},{2,3}};
        check(q[0], q[i], values[j], q[k]);
        negctrl @ pow(0) @ pair r[i], q[0], q[j];",
	)?;
	let block = program.blocks.first().or_fail()?;
	let calls = block
		.instructions
		.iter()
		.filter(|op| matches!(op.kind, K::Call { .. }))
		.collect::<Vec<_>>();
	let [mixed, gate] = calls.as_slice() else {
		return fail!("missing calls");
	};
	verify_true!(mixed.kind.memory().is_some())?;
	verify_true!(mixed.order.is_some())?;
	verify_false!(gate.kind.memory().is_some())?;
	verify_false!(gate.order.is_some())?;
	let (args, controls) = gate.call_operands().or_fail()?;
	verify_eq!(args.len(), 2)?;
	verify_eq!(controls.len(), 1)?;
	let checks = block
		.instructions
		.iter()
		.filter_map(|op| match &op.kind {
			K::CheckedTake { checks } => Some(checks.as_slice()),
			_ => None,
		})
		.collect::<Vec<_>>();
	verify_true!(matches!(
		checks.as_slice(),
		[
			[
				Selection { .. },
				Selection { .. },
				Reference(_),
				Selection { .. }
			],
			[
				Selection { register: 0, .. },
				Selection { register: 0, .. },
				Power(_),
				Selection { register: 1, .. }
			]
		]
	))
}

#[gtest]
fn order_reaches_nested_classical_failure_through_static_calls_without_memory() -> Result<()> {
	let program = promote(
		"def inner(int n) -> int { return 1/n; }
        def outer(qubit q, int n) -> int { x q; return inner(n); }
        input int n; qubit[3] q; h q[2]; reset q[0];
        output int result = outer(q[1], n);",
	)?;
	let calls = program
		.blocks
		.iter()
		.flat_map(|b| &b.instructions)
		.filter(|op| matches!(op.kind, K::Call { .. }))
		.collect::<Vec<_>>();
	verify_eq!(calls.len(), 2)?;
	for call in calls {
		verify_true!(call.order.is_some())?;
		verify_eq!(call.kind.memory(), None)?;
		verify_eq!(call.results.len(), 1)?;
	}
	let block = program.blocks.first().or_fail()?;
	let reset = block
		.instructions
		.iter()
		.find(|op| matches!(op.kind, K::Reset))
		.or_fail()?;
	let call = block
		.instructions
		.iter()
		.find(|op| matches!(op.kind, K::Call { .. }))
		.or_fail()?;
	verify_eq!(reset.order.or_fail()?.output, call.order.or_fail()?.input)
}

#[gtest]
fn finite_fragment_preserves_oracle_control_and_payload_order_and_zero_qubit_phase() -> Result<()> {
	use crate::semantic::{builder::Builder, finite::FiniteOperation as F};
	let mut builder = Builder::new()?;
	let q = builder.qubit("q", 1)?;
	let r = builder.qubit("r", 1)?;
	builder.append_finite_fragment(
		vec![
			F::Gate {
				gate: crate::GateKind::GlobalPhase,
				arguments: vec![4],
				targets: vec![],
				controls: vec![],
			},
			F::Oracle {
				capture: 2,
				targets: vec![1],
				controls: vec![(0, false)],
			},
			F::Payload {
				capture: 3,
				operands: vec![0, 1],
			},
		],
		&[q, r],
		&[],
	)?;
	let limits = CompileLimits::default();
	let program = verified(builder.finish(limits)?.into_ssa()?)?;
	let block = program.blocks.first().or_fail()?;
	let phase = block
		.instructions
		.iter()
		.find(|op| {
			matches!(
				op.kind,
				K::Gate {
					gate: crate::GateKind::GlobalPhase,
					..
				}
			)
		})
		.or_fail()?;
	verify_eq!(phase.linear_uses().count(), 0)?;
	verify_eq!(phase.linear_definitions().count(), 0)?;
	let call = block
		.instructions
		.iter()
		.find(|op| matches!(op.kind, K::Call { .. }))
		.or_fail()?;
	let payload = block
		.instructions
		.iter()
		.find(|op| matches!(op.kind, K::Payload { capture: 3 }))
		.or_fail()?;
	verify_eq!(call.order, None)?;
	verify_eq!(
		payload.linear_operands,
		call.linear_results
			.iter()
			.rev()
			.map(|v| v.id)
			.collect::<Vec<_>>()
	)?;
	let oracle = program
		.regions
		.iter()
		.find(|r| r.oracle.is_some())
		.or_fail()?;
	let body = program.blocks.get(oracle.entry.index()).or_fail()?;
	verify_eq!(body.linear_arguments.len(), 2)?;
	verify_eq!(
		body.linear_outputs,
		body.linear_arguments
			.iter()
			.map(|v| v.id)
			.collect::<Vec<_>>()
	)
}

#[gtest]
fn inverse_through_a_nested_numerical_oracle_can_fail_but_adjoint_cannot() -> Result<()> {
	use crate::semantic::builder::{Builder, Modifier};
	let mut builder = Builder::new()?;
	let oracle = builder.oracle("num", 1, 0)?;
	let outer = builder.define_gate("wrapper", 0, 1, |b, _, qs| {
		b.call_gate(&oracle, &[], qs, &[])
	})?;
	let q = builder.qubit("q", 1)?;
	for modifier in [
		Modifier::Adjoint,
		Modifier::Inverse,
		Modifier::Power(builder.integer::<64>(1)?),
	] {
		builder.call_gate(&outer, &[], std::slice::from_ref(&q), &[modifier])?;
	}
	let limits = CompileLimits::default();
	let program = verified(builder.finish(limits)?.into_ssa()?)?;
	let orders = program
		.blocks
		.first()
		.or_fail()?
		.instructions
		.iter()
		.filter(|op| matches!(op.kind, K::Call { .. }))
		.map(|op| op.order.is_some())
		.collect::<Vec<_>>();
	verify_eq!(orders, vec![false, true, true])
}

#[gtest]
fn loop_exit_keeps_the_original_classical_results_and_source_locations() -> Result<()> {
	let draft = lower(
		"input int stop; qubit[4] q; bit[4] out;
        for int i in [0:2] {
            if (i == stop) { break; }
            rx(sin(-float(i))) q[i];
            out[i] = measure q[i];
            if (i == 1) {continue;}
            reset q[i+1];
        }
        barrier q;",
	)?;
	let program = verified(draft.clone())?;
	verify_eq!(program.blocks.len(), draft.blocks().len())?;
	for (block, original) in program.blocks.iter().zip(draft.blocks()) {
		let source = original
			.instructions
			.iter()
			.flat_map(|op| {
				op.results
					.iter()
					.filter(|v| v.ty != ssa::Type::Memory)
					.map(|v| (op.span, v))
			})
			.collect::<Vec<_>>();
		let promoted = block
			.instructions
			.iter()
			.flat_map(|op| {
				op.results
					.iter()
					.filter(|v| v.ty != ssa::Type::Memory)
					.map(|v| (op.span, v))
			})
			.collect::<Vec<_>>();
		verify_eq!(promoted, source)?;
	}
	Ok(())
}

#[gtest]
fn promotion_charges_order_and_quantum_definitions_and_rejects_storage_shortfalls() -> Result<()> {
	use crate::diagnostic::ResourceKind;
	let draft = lower("qubit q;")?;
	// One region, classical memory and order arguments, allocation and qubit.
	let limits = CompileLimits {
		nodes: 5,
		..CompileLimits::default()
	};
	draft.clone().into_linear(limits)?.verify(limits)?;
	let short = draft
		.clone()
		.into_linear(CompileLimits { nodes: 4, ..limits })
		.err()
		.or_fail()?
		.resource
		.or_fail()?;
	verify_eq!(short.resource, ResourceKind::CompileNodes)?;
	verify_eq!(short.requested, 5)?;
	let storage = draft
		.into_linear(CompileLimits {
			storage_bytes: 1,
			..limits
		})
		.err()
		.or_fail()?
		.resource
		.or_fail()?;
	verify_eq!(storage.resource, ResourceKind::StorageBytes)
}
