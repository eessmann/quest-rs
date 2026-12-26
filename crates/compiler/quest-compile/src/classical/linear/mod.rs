//! Exact classical transformations of independently verified linear SSA.
mod cleanup;
mod constants;
mod rewrite;
#[cfg(test)]
mod tests;

use super::{
	Budget, CompileLimits, OptimizationLimits, OptimizationReport, SemanticError, scalar_equal,
};
use quest_language::ssa::{
	BlockId, Terminator,
	linear::{Program, VerifiedProgram},
};
use std::collections::{BTreeMap, BTreeSet};

/// Consume an immutable verified program and publish only a reverified transformed result.
///
/// Preserve the original snapshot on a no-op. Failure exposes no partial candidate.
/// Export syntax, sources and host captures remain with their external owning wrapper.
///
/// # Errors
/// Reports exhausted analysis budgets or independent verification failures.
fn optimize(
	program: VerifiedProgram,
	limits: OptimizationLimits,
) -> Result<(VerifiedProgram, OptimizationReport), SemanticError> {
	preflight(&program, limits)?;
	let mut report = OptimizationReport::new(program.snapshot());
	let original = program;
	let mut program = original.program().clone();
	let mut budget = Budget {
		remaining: limits.work,
		limit: limits.work,
	};
	let (lattice, rounds) = constants::analyze(&program, limits, &mut budget)?;
	report.analysis_rounds = rounds;
	let protected = constants::deferred(&program, &lattice);
	(report.constants_folded, report.branches_simplified) =
		constants::apply(&mut program, &lattice, &protected, &mut budget)?;
	drop(lattice);
	report.unreachable_blocks_removed = prune(&mut program)?;
	report.common_expressions_removed =
		cleanup::common_expressions(&mut program, &protected, &mut budget)?;
	drop(protected);
	report.dead_instructions_removed = cleanup::dead_instructions(&mut program, &mut budget)?;
	super::order::repair(&mut program)?;
	report.work = limits.work.saturating_sub(budget.remaining);
	let compile = CompileLimits {
		storage_bytes: limits.compile.storage_bytes.min(limits.storage_bytes),
		..limits.compile
	};
	let verified = program.verify(compile)?;
	if report.constants_folded == 0
		&& report.branches_simplified == 0
		&& report.unreachable_blocks_removed == 0
		&& report.common_expressions_removed == 0
		&& report.dead_instructions_removed == 0
	{
		return Ok((original, report));
	}
	report.claim = report.claim.changed(
		crate::OptimizerSnapshot::Structured(verified.snapshot()),
		crate::PassClaim::ExactAlgebra,
	);
	Ok((verified, report))
}
fn preflight(program: &VerifiedProgram, limits: OptimizationLimits) -> Result<(), SemanticError> {
	let nodes = program.blocks().iter().try_fold(0usize, |count, block| {
		count
			.checked_add(block.arguments.len())
			.and_then(|count| count.checked_add(block.linear_arguments.len()))
			.and_then(|count| count.checked_add(block.instructions.len()))
			.ok_or_else(|| SemanticError::budget("optimizer node count overflow"))
	})?;
	let working = program
		.retained_bytes()?
		.checked_mul(3)
		.and_then(|size| {
			nodes
				.checked_mul(512)
				.and_then(|nodes| size.checked_add(nodes))
		})
		.ok_or_else(|| SemanticError::budget("optimizer storage estimate overflow"))?;
	if working > limits.storage_bytes {
		return Err(SemanticError::limit(
			quest_language::diagnostic::ResourceKind::StorageBytes,
			working,
			limits.storage_bytes,
			"optimizer working storage budget exceeded",
		));
	}
	Ok(())
}

// The surviving blocks keep their order. Reuse the dense prefix of IDs
// from this publication and leave the whole linear tuples on their blocks.
fn prune(program: &mut Program) -> Result<usize, SemanticError> {
	let mut pending = program.regions.iter().map(|r| r.entry).collect::<Vec<_>>();
	let mut live = BTreeSet::new();
	while let Some(id) = pending.pop() {
		if live.insert(id) {
			let block = program
				.blocks
				.get(id.index())
				.ok_or_else(|| SemanticError::invalid("missing successor"))?;
			pending.extend(block.successors().map(|(edge, _)| edge.target));
		}
	}
	let ids = program
		.blocks
		.iter()
		.filter(|b| live.contains(&b.id))
		.zip(&program.blocks)
		.map(|(original, compact)| (original.id, compact.id))
		.collect::<BTreeMap<_, _>>();
	let remap = |id: BlockId| {
		ids.get(&id)
			.copied()
			.ok_or_else(|| SemanticError::invalid("missing reachable block"))
	};
	let removed = program.blocks.len().saturating_sub(live.len());
	program.blocks.retain(|b| live.contains(&b.id));
	for region in &mut program.regions {
		region.entry = remap(region.entry)?;
	}
	let mut predecessors = vec![Vec::new(); program.blocks.len()];
	for block in &mut program.blocks {
		block.id = remap(block.id)?;
		let mut update = |edge: &mut quest_language::ssa::Edge| -> Result<(), SemanticError> {
			edge.target = remap(edge.target)?;
			let incoming = predecessors
				.get_mut(edge.target.index())
				.ok_or_else(|| SemanticError::invalid("missing predecessor list"))?;
			if incoming.last() != Some(&block.id) {
				incoming.push(block.id);
			}
			Ok(())
		};
		match &mut block.terminator {
			Some(Terminator::Branch {
				then_edge,
				else_edge,
				..
			}) => {
				update(then_edge)?;
				update(else_edge)?;
			}
			Some(Terminator::Jump(edge)) => update(edge)?,
			_ => {}
		}
	}
	for (block, incoming) in program.blocks.iter_mut().zip(predecessors) {
		block.predecessors = incoming;
	}
	Ok(removed)
}
