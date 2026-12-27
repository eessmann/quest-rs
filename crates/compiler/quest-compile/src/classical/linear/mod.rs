//! Exact classical transformations of independently verified linear SSA.
mod cleanup;
mod constants;
mod rewrite;
#[cfg(test)]
mod tests;

use super::{
	Budget, OptimizationLimits, OptimizationReport, SemanticError, reserve, scalar_equal,
	table_bytes,
};
use quest_language::ssa::{
	self, BlockHandle, BlockId, Program, RegionId, RoutineBody, RoutineId, Terminator, ValueId,
	VerifiedProgram, VerifiedRoutineProgram,
};
use std::collections::{BTreeMap, BTreeSet};

// The two owners use the same linear CFG. Only the representation of
// runtime powers differs inside an instruction.
type Block<R> = ssa::Block<R, <R as Flow>::Modifiers>;
type Kind<R> = ssa::InstructionKind<R, <R as Flow>::Modifiers>;
trait Flow: Copy + Ord {
	type Modifiers: Clone + PartialEq;
	fn operands(kind: &Kind<Self>) -> Vec<ValueId>;
	fn rewrite_powers(
		modifiers: &mut Self::Modifiers,
		replace: impl Fn(&mut ValueId),
		budget: &mut Budget,
	) -> Result<(), SemanticError>;
}
impl Flow for RegionId {
	type Modifiers = Vec<ssa::GateModifier>;
	fn operands(kind: &Kind<Self>) -> Vec<ValueId> {
		kind.operands()
	}
	fn rewrite_powers(
		modifiers: &mut Self::Modifiers,
		replace: impl Fn(&mut ValueId),
		budget: &mut Budget,
	) -> Result<(), SemanticError> {
		for modifier in modifiers {
			budget.tick()?;
			if let ssa::GateModifier::Power(id) = modifier {
				replace(id);
			}
		}
		Ok(())
	}
}
impl Flow for RoutineId {
	type Modifiers = ssa::CallModifiers<ssa::Repetition>;
	fn operands(kind: &Kind<Self>) -> Vec<ValueId> {
		kind.classical_operands()
	}
	fn rewrite_powers(
		modifiers: &mut Self::Modifiers,
		replace: impl Fn(&mut ValueId),
		budget: &mut Budget,
	) -> Result<(), SemanticError> {
		// Each dynamic use also occurs in its checked take. Keep intervening
		// known factors and repeated IDs in their original product order.
		if let ssa::Repetition::Loop(factors) = &mut modifiers.repeat {
			for factor in factors {
				budget.tick()?;
				if let ssa::PowerFactor::Value(id) = factor {
					replace(id);
				}
			}
		}
		Ok(())
	}
}

struct Pass {
	limits: OptimizationLimits,
	budget: Budget,
	report: OptimizationReport,
}
impl Pass {
	fn new(snapshot: ssa::SnapshotId, mut limits: OptimizationLimits) -> Self {
		limits.compile.storage_bytes = limits.compile.storage_bytes.min(limits.storage_bytes);
		Self {
			limits,
			budget: Budget {
				remaining: limits.work,
				limit: limits.work,
			},
			report: OptimizationReport::new(snapshot),
		}
	}

	fn analyze<R: Flow>(
		&mut self,
		blocks: &[Block<R>],
		entries: impl Iterator<Item = BlockId>,
	) -> Result<constants::Lattice, SemanticError> {
		let (lattice, rounds) = constants::analyze(
			blocks,
			entries,
			self.report.analysis_rounds..self.limits.rounds,
			&mut self.budget,
		)?;
		self.report.analysis_rounds = rounds;
		Ok(lattice)
	}

	fn choices<R: Flow>(
		&mut self,
		blocks: &[Block<R>],
		lattice: &constants::Lattice,
		handle: impl Fn(BlockId) -> Option<BlockHandle>,
	) -> Result<Vec<(BlockHandle, bool)>, SemanticError> {
		let mut decisions = Vec::new();
		for block in blocks {
			self.budget.tick()?;
			if let Some(choice) = block
				.terminator
				.as_ref()
				.and_then(|term| constants::decision(term, lattice))
			{
				decisions.push((
					handle(block.id).ok_or_else(|| SemanticError::invalid("unknown branch"))?,
					choice,
				));
			}
		}
		self.report.branches_simplified = decisions.len();
		Ok(decisions)
	}

	fn rewrite<R: Flow>(
		&mut self,
		blocks: &mut [Block<R>],
		slots: &[ssa::Slot<R>],
		lattice: constants::Lattice,
		cfg: impl Fn(R) -> bool,
	) -> Result<bool, SemanticError> {
		let protected = constants::deferred(blocks, slots, &lattice);
		let report = &mut self.report;
		report.constants_folded =
			constants::apply(blocks, &cfg, &lattice, &protected, &mut self.budget)?;
		drop(lattice);
		report.common_expressions_removed =
			cleanup::common_expressions(blocks, &cfg, &protected, &mut self.budget)?;
		drop(protected);
		report.dead_instructions_removed =
			cleanup::dead_instructions(blocks, &cfg, &mut self.budget)?;
		Ok(report.constants_folded != 0
			|| report.common_expressions_removed != 0
			|| report.dead_instructions_removed != 0)
	}

	fn finish(mut self, snapshot: ssa::SnapshotId) -> OptimizationReport {
		self.report.work = self.limits.work.saturating_sub(self.budget.remaining);
		let output = crate::OptimizerSnapshot::Structured(snapshot);
		if output != self.report.claim.input() {
			self.report.claim = self
				.report
				.claim
				.changed(output, crate::PassClaim::ExactAlgebra);
		}
		self.report
	}
}

fn entries(owner: &VerifiedRoutineProgram) -> impl Iterator<Item = BlockId> {
	owner
		.program()
		.routines
		.iter()
		.filter_map(|r| match r.body {
			RoutineBody::ControlFlow { entry } => Some(entry),
			RoutineBody::Coherent(_) => None,
		})
}

pub fn optimize_routines(
	owner: &VerifiedRoutineProgram,
	limits: OptimizationLimits,
) -> Result<(VerifiedRoutineProgram, OptimizationReport), SemanticError> {
	let mut pass = Pass::new(owner.snapshot(), limits);
	let blocks = &owner.program().blocks;
	reserve(pass.limits.compile, working_bytes(owner)?)?;
	let mut lattice = pass.analyze(blocks, entries(owner))?;
	let decisions = pass.choices(blocks, &lattice, |id| owner.block_handle(id))?;
	// The checked pruner accounts for the input, output and shared bank.
	// The current value lattice and decisions remain live during the call.
	let scratch = lattice
		.len()
		.checked_add(decisions.len())
		.and_then(|n| n.checked_mul(512))
		.ok_or_else(|| SemanticError::budget("branch selection storage"))?;
	let compact = owner.prune(&decisions, reserve(pass.limits.compile, scratch)?)?;
	drop(decisions);
	if compact.snapshot() != owner.snapshot() {
		// Compaction assigns new identities to every definition and use.
		drop(lattice);
		pass.limits.compile = reserve(pass.limits.compile, table_bytes(owner)?)?;
		reserve(pass.limits.compile, working_bytes(&compact)?)?;
		pass.report.unreachable_blocks_removed =
			blocks.len().saturating_sub(compact.program().blocks.len());
		lattice = pass.analyze(&compact.program().blocks, entries(&compact))?;
	}
	let mut edited = compact.program().clone();
	// Caller bindings are complete, ordered source checkpoints. Their
	// consumers include phase terms and even deleted coherent operations.
	let changed = pass.rewrite(&mut edited.blocks, &edited.slots, lattice, |id| {
		compact
			.program()
			.routine(id)
			.is_some_and(|r| matches!(r.body, RoutineBody::ControlFlow { .. }))
	})?;
	let verified = if changed {
		super::order::repair_routines(&compact, &mut edited)?;
		edited.verify_with_captures(
			compact.captures().clone(),
			reserve(pass.limits.compile, table_bytes(&compact)?)?,
		)?
	} else {
		compact
	};
	let report = pass.finish(verified.snapshot());
	Ok((verified, report))
}

/// Consume an immutable verified program and publish only a reverified transformed result.
///
/// Preserve the original snapshot on a no-op. Failure exposes no partial candidate.
/// Export syntax, sources and host captures remain with their external owning wrapper.
///
/// # Errors
/// Reports exhausted analysis budgets or independent verification failures.
pub fn optimize(
	program: VerifiedProgram,
	limits: OptimizationLimits,
) -> Result<(VerifiedProgram, OptimizationReport), SemanticError> {
	let working = estimate(program.blocks(), program.retained_bytes()?, 0)?;
	reserve(
		quest_language::semantic::CompileLimits {
			storage_bytes: limits.storage_bytes,
			..limits.compile
		},
		working,
	)?;
	let mut pass = Pass::new(program.snapshot(), limits);
	let lattice = pass.analyze(program.blocks(), program.regions().iter().map(|r| r.entry))?;
	let choices = pass.choices(program.blocks(), &lattice, |id| program.block_handle(id))?;
	let mut raw = program.program().clone();
	for (handle, choice) in choices {
		let Some(block) = raw.blocks.get_mut(handle.id().index()) else {
			return Err(SemanticError::invalid("missing branch"));
		};
		let Some(Terminator::Branch {
			then_edge,
			else_edge,
			..
		}) = block.terminator.take()
		else {
			return Err(SemanticError::invalid("expected branch"));
		};
		block.terminator = Some(Terminator::Jump(if choice { then_edge } else { else_edge }));
	}
	// The outgoing representation preserves value IDs through block pruning.
	pass.report.unreachable_blocks_removed = prune(&mut raw)?;
	let changed = pass.rewrite(&mut raw.blocks, &raw.slots, lattice, |_| true)?;
	super::order::repair(&mut raw)?;
	let verified = raw.verify(pass.limits.compile)?;
	let output = if changed
		|| pass.report.branches_simplified != 0
		|| pass.report.unreachable_blocks_removed != 0
	{
		verified
	} else {
		program
	};
	let report = pass.finish(output.snapshot());
	Ok((output, report))
}

pub fn working_bytes(owner: &VerifiedRoutineProgram) -> Result<usize, SemanticError> {
	estimate(
		&owner.program().blocks,
		owner.retained_bytes(),
		owner.capture_bytes(),
	)
}

// Input, candidate, transient instruction copies, and analysis maps.
// All of these share one immutable capture bank.
fn estimate<R: Flow>(
	blocks: &[Block<R>],
	retained: usize,
	bank: usize,
) -> Result<usize, SemanticError> {
	let nodes = blocks.iter().try_fold(0usize, |count, block| {
		count
			.checked_add(block.arguments.len())
			.and_then(|count| count.checked_add(block.linear_arguments.len()))
			.and_then(|count| count.checked_add(block.instructions.len()))
			.ok_or_else(|| SemanticError::budget("optimizer node count overflow"))
	})?;
	retained
		.checked_sub(bank)
		.and_then(|n| n.checked_mul(3))
		.and_then(|n| n.checked_add(bank))
		.and_then(|size| {
			nodes
				.checked_mul(512)
				.and_then(|nodes| size.checked_add(nodes))
		})
		.ok_or_else(|| SemanticError::budget("optimizer storage estimate overflow"))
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
