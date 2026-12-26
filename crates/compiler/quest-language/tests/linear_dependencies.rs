//! Quantum dependencies and admission at the verified program boundary.
use googletest::prelude::*;
use quest_language::{
	SourceId, SourceSnapshot,
	diagnostic::ResourceKind,
	semantic::{CompileLimits, ErrorKind, admit},
	ssa::linear::{InstructionKind, LinearType, VerifiedProgram},
	syntax::parse_source,
};

fn compile(text: &str) -> Result<VerifiedProgram> {
	let limits = CompileLimits::default();
	let source = SourceSnapshot::new(SourceId::new(9), "dependencies.qasm", text);
	let verified = admit(parse_source(&source)?, limits)?.into_ssa()?;
	Ok(verified.into_linear(limits)?.verify(limits)?)
}

#[gtest]
fn disjoint_elements_can_exchange_order_but_cannot_cross_a_run_time_access() -> Result<()> {
	let program = compile("qubit[2] q; input int i; x q[0]; h q[1]; x q[i]; z q[0];")?;
	let [block] = program.blocks() else {
		return fail!("expected straight-line gates");
	};
	let gates = block
		.instructions
		.iter()
		.enumerate()
		.filter(|(_, op)| matches!(op.kind, InstructionKind::Gate { .. }))
		.map(|(index, _)| index)
		.collect::<Vec<_>>();
	let &[x, h, indexed, z] = gates.as_slice() else {
		return fail!("expected four gates");
	};
	let exchanged = |a, b| -> Result<_> {
		let mut candidate = program.clone().into_unverified();
		candidate
			.blocks
			.first_mut()
			.or_fail()?
			.instructions
			.swap(a, b);
		Ok(candidate)
	};
	exchanged(x, h)?.verify(CompileLimits::default())?;
	for position in [x, h, z] {
		let error = exchanged(position, indexed)?
			.verify(CompileLimits::default())
			.err()
			.or_fail()?;
		verify_eq!(error.kind, ErrorKind::InvalidIr)?;
	}
	Ok(())
}

#[gtest]
fn a_coupled_gate_consumes_and_replaces_both_qubits_in_operand_order() -> Result<()> {
	let program = compile("qubit[2] q; h q[0]; x q[1]; cx q[0], q[1]; z q[1]; h q[0];")?;
	let gates = program
		.blocks()
		.iter()
		.flat_map(|block| &block.instructions)
		.filter(|op| matches!(op.kind, InstructionKind::Gate { .. }))
		.collect::<Vec<_>>();
	let [h, x, cx, target, control] = gates.as_slice() else {
		return fail!("expected a coupled gate between two pairs of single-qubit gates");
	};
	verify_eq!(
		cx.linear_operands.as_slice(),
		&[
			h.linear_results.first().or_fail()?.id,
			x.linear_results.first().or_fail()?.id,
		]
	)?;
	let [first, second] = cx.linear_results.as_slice() else {
		return fail!("expected a result for each operand");
	};
	verify_ne!(first.id, second.id)?;
	verify_eq!(target.linear_operands.as_slice(), &[second.id])?;
	verify_eq!(control.linear_operands.as_slice(), &[first.id])
}

#[gtest]
fn both_branch_arms_and_the_loop_body_forward_their_updated_qubit() -> Result<()> {
	let program = compile(
		"input bool flag; qubit q; int n=2; if(flag) { x q; } else { h q; } while(n>0) { z q; n-=1; }",
	)?;
	let gates = program
		.blocks()
		.iter()
		.flat_map(|block| {
			block
				.instructions
				.iter()
				.filter(|op| matches!(op.kind, InstructionKind::Gate { .. }))
				.map(move |gate| (block, gate))
		})
		.collect::<Vec<_>>();
	verify_eq!(gates.len(), 3)?;
	for (block, gate) in gates {
		let input = block.linear_arguments.first().or_fail()?;
		verify_eq!(input.ty, LinearType::Qubit)?;
		verify_eq!(gate.linear_operands.as_slice(), &[input.id])?;
		let output = gate.linear_results.first().or_fail()?.id;
		verify_ne!(input.id, output)?;
		let mut successors = block.successors();
		let (_, outgoing) = successors.next().or_fail()?;
		verify_eq!(outgoing.first(), Some(&output))?;
		verify_true!(successors.next().is_none())?;
	}
	Ok(())
}

#[gtest]
fn caller_and_callee_must_use_separate_qubit_values() -> Result<()> {
	let program = compile("def flip(qubit q) { x q; } qubit q; flip(q);")?;
	let caller = program
		.blocks()
		.iter()
		.find(|block| block.region == program.program().entry)
		.or_fail()?;
	let call = caller
		.instructions
		.iter()
		.find(|op| matches!(op.kind, InstructionKind::Call { .. }))
		.or_fail()?;
	let mut candidate = program.clone().into_unverified();
	let gate = candidate
		.blocks
		.iter_mut()
		.filter(|block| block.region != caller.region)
		.flat_map(|block| &mut block.instructions)
		.find(|op| matches!(op.kind, InstructionKind::Gate { .. }))
		.or_fail()?;
	verify_ne!(gate.linear_operands, call.linear_operands)?;
	gate.linear_operands.clone_from(&call.linear_operands);
	let error = candidate.verify(CompileLimits::default()).err().or_fail()?;
	verify_eq!(error.kind, ErrorKind::InvalidIr)
}

#[gtest]
fn block_handles_expire_on_reverification_even_with_unchanged_ids() -> Result<()> {
	let program = compile("qubit q; x q;")?;
	let block = program.blocks().first().or_fail()?;
	let handle = program.block_handle(block.id).or_fail()?;
	verify_eq!(program.clone().block(handle), Some(block))?;
	let fresh = program.into_unverified().verify(CompileLimits::default())?;
	verify_ne!(handle.snapshot(), fresh.snapshot())?;
	verify_that!(fresh.block(handle), none())?;
	let other = compile("qubit q; x q;")?;
	verify_that!(other.block_handle(handle.id()), none())?;
	verify_that!(other.block(handle), none())
}

#[gtest]
fn branch_and_loop_verification_admit_exact_block_and_storage_limits() -> Result<()> {
	for source in [
		"input bool flag; qubit q; if(flag) { x q; } else { h q; }",
		"qubit q; int n=2; while(n>0) { x q; n-=1; }",
	] {
		let program = compile(source)?.into_unverified();
		let limits = CompileLimits {
			blocks: program.blocks.len(),
			..CompileLimits::default()
		};
		let short = CompileLimits {
			blocks: limits.blocks.checked_sub(1).or_fail()?,
			..limits
		};
		let usage = program
			.clone()
			.verify(short)
			.err()
			.or_fail()?
			.resource
			.or_fail()?;
		verify_eq!(usage.resource, ResourceKind::CompileBlocks)?;
		verify_eq!(usage.requested, u64::try_from(limits.blocks)?)?;

		let verify = |storage_bytes| {
			program.clone().verify(CompileLimits {
				storage_bytes,
				..limits
			})
		};
		let usage = verify(0).err().or_fail()?.resource.or_fail()?;
		verify_eq!(usage.resource, ResourceKind::StorageBytes)?;
		let exact = usize::try_from(usage.requested)?;
		verify(exact)?;
		let short = verify(exact.checked_sub(1).or_fail()?)
			.err()
			.or_fail()?
			.resource
			.or_fail()?;
		verify_eq!(short.resource, ResourceKind::StorageBytes)?;
		verify_eq!(short.requested, usage.requested)?;
	}
	Ok(())
}
