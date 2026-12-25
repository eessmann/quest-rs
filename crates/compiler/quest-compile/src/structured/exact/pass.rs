//! Straight-line and block-level exact SSA rewriting passes.
use super::{
	Budget, Context, Result, StructuredOccurrence, StructuredQuantumOptions,
	StructuredQuantumReport, StructuredQuantumRewrite, affine, resolve,
};
use crate::{LanguageError, LinearOptions, Program, Verified};
use quest_language::{
	semantic::CompileLimits,
	ssa::{self, InstructionKind as K, ValueId},
};
use std::collections::{BTreeMap, BTreeSet};

fn transform_block(
	block: &mut ssa::Block,
	context: &Context<'_>,
	options: StructuredQuantumOptions,
	budget: &mut Budget,
	report: &mut StructuredQuantumReport,
	replacements: &mut BTreeMap<ValueId, ValueId>,
) -> Result<()> {
	let original = std::mem::take(&mut block.instructions);
	let mut output = vec![];
	let mut offset = 0;
	while let Some(item) = original.get(offset) {
		budget.charge(1)?;
		if resolve::gate(item, context).is_none() {
			output.push(item.clone());
			offset = offset
				.checked_add(1)
				.ok_or(LanguageError::Budget("quantum offset"))?;
			continue;
		}
		let mut gates = vec![];
		let mut positions = vec![];
		let mut end = offset;
		for (position, item) in original.iter().enumerate().skip(offset) {
			if gates.len() == options.linear.max_window_operations {
				break;
			}
			budget.charge(1)?;
			if let Some(value) = resolve::gate(item, context) {
				gates.push(value);
				positions.push(position);
			} else if !matches!(item.kind, K::Constant(_)) {
				break;
			}
			end = position
				.checked_add(1)
				.ok_or(LanguageError::Budget("quantum offset"))?;
		}
		report.windows = report
			.windows
			.checked_add(1)
			.ok_or(LanguageError::Budget("quantum report"))?;
		let candidate = affine::resynthesize(
			&affine::cancel(gates, budget, report)?,
			options,
			budget,
			report,
		)?;
		let window = original.get(offset..end).ok_or(crate::Error::InvalidId)?;
		if candidate.len() < positions.len() {
			// Constants are nontrapping and independent; moving them before the
			// rewritten gates makes every reused index/argument dominate its use.
			output.extend(
				window
					.iter()
					.filter(|item| matches!(item.kind, K::Constant(_)))
					.cloned(),
			);
			let mut memory = item.kind.memory().ok_or(crate::Error::InvalidId)?;
			let mut outputs = vec![];
			for (candidate, &position) in candidate.into_iter().zip(&positions) {
				let template = original.get(position).ok_or(crate::Error::InvalidId)?;
				let instruction = resolve::emit(candidate, template, memory);
				memory = resolve::memory_result(&instruction)?;
				outputs.push(memory);
				output.push(instruction);
			}
			let mut inputs = vec![];
			for (ordinal, &position) in positions.iter().enumerate() {
				let source = original.get(position).ok_or(crate::Error::InvalidId)?;
				let old = resolve::memory_result(source)?;
				if ordinal >= outputs.len() {
					replacements.insert(old, memory);
				}
				inputs.push(StructuredOccurrence {
					block: block.id,
					instruction: position,
					memory: old,
					span: source.span,
				});
			}
			report
				.rewrites
				.push(StructuredQuantumRewrite { inputs, outputs });
		} else {
			output.extend_from_slice(window);
		}
		offset = end;
	}
	block.instructions = output;
	Ok(())
}
pub(super) fn reaches_block(
	blocks: &[ssa::Block],
	from: ssa::BlockId,
	target: ssa::BlockId,
	budget: &mut Budget,
) -> Result<bool> {
	let mut pending = vec![from];
	let mut visited = BTreeSet::new();
	while let Some(id) = pending.pop() {
		budget.charge(1)?;
		if id == target {
			return Ok(true);
		}
		if !visited.insert(id) {
			continue;
		}
		let block = blocks.get(id.index()).ok_or(crate::Error::InvalidId)?;
		if let Some(terminator) = &block.terminator {
			let edges = terminator.edges();
			budget.charge(edges.len())?;
			pending.extend(edges.into_iter().map(|edge| edge.target));
		}
	}
	Ok(false)
}

#[allow(clippy::too_many_lines)] // CFG proof, rewrite publication, and provenance stay in one transaction.
pub(super) fn transform_straight_chains(
	blocks: &mut [ssa::Block],
	context: &Context<'_>,
	budget: &mut Budget,
	report: &mut StructuredQuantumReport,
	replacements: &mut BTreeMap<ValueId, ValueId>,
) -> Result<()> {
	for start_index in 0..blocks.len() {
		budget.charge(1)?;
		let Some(start) = blocks.get(start_index) else {
			continue;
		};
		let Some(first_position) = start
			.instructions
			.iter()
			.rposition(|item| matches!(item.kind, K::Gate { .. }))
		else {
			continue;
		};
		let after_first = first_position
			.checked_add(1)
			.ok_or(LanguageError::Budget("quantum position"))?;
		if !start
			.instructions
			.iter()
			.skip(after_first)
			.all(|item| matches!(item.kind, K::Constant(_)))
		{
			continue;
		}
		let first_item = start
			.instructions
			.get(first_position)
			.ok_or(crate::Error::InvalidId)?;
		let Some(first_gate) = resolve::gate(first_item, context) else {
			continue;
		};
		let Some(ssa::Terminator::Jump(edge)) = &start.terminator else {
			continue;
		};
		let mut next = edge.target;
		let mut previous = start.id;
		let mut seen = BTreeSet::new();
		let endpoint = loop {
			budget.charge(1)?;
			if !seen.insert(next) || reaches_block(blocks, next, start.id, budget)? {
				break None;
			}
			let block = blocks.get(next.index()).ok_or(crate::Error::InvalidId)?;
			if block.region != start.region || block.predecessors.as_slice() != [previous] {
				break None;
			}
			if let Some(item) = block.instructions.first() {
				break resolve::gate(item, context)
					.filter(|candidate| affine::inverses(&first_gate, candidate))
					.map(|_| next.index());
			}
			if block.arguments.len() != 1 {
				break None;
			}
			let Some(ssa::Terminator::Jump(edge)) = &block.terminator else {
				break None;
			};
			previous = block.id;
			next = edge.target;
		};
		let Some(end_index) = endpoint else { continue };
		if end_index == start_index {
			continue;
		}
		let first = blocks
			.get(start_index)
			.ok_or(crate::Error::InvalidId)?
			.instructions
			.get(first_position)
			.ok_or(crate::Error::InvalidId)?
			.clone();
		let last = blocks
			.get(end_index)
			.ok_or(crate::Error::InvalidId)?
			.instructions
			.first()
			.ok_or(crate::Error::InvalidId)?
			.clone();
		let first_old = resolve::memory_result(&first)?;
		let last_old = resolve::memory_result(&last)?;
		let first_prior = first.kind.memory().ok_or(crate::Error::InvalidId)?;
		let last_prior = last.kind.memory().ok_or(crate::Error::InvalidId)?;
		budget.charge(4)?;
		replacements.insert(first_old, first_prior);
		replacements.insert(last_old, last_prior);
		let start_id = blocks.get(start_index).ok_or(crate::Error::InvalidId)?.id;
		let end_id = blocks.get(end_index).ok_or(crate::Error::InvalidId)?.id;
		blocks
			.get_mut(start_index)
			.ok_or(crate::Error::InvalidId)?
			.instructions
			.remove(first_position);
		blocks
			.get_mut(end_index)
			.ok_or(crate::Error::InvalidId)?
			.instructions
			.remove(0);
		report.after_gates = report
			.after_gates
			.checked_sub(2)
			.ok_or(LanguageError::Budget("quantum report"))?;
		report.inverse_pairs = report
			.inverse_pairs
			.checked_add(1)
			.ok_or(LanguageError::Budget("quantum report"))?;
		report.rewrites.push(StructuredQuantumRewrite {
			inputs: vec![
				StructuredOccurrence {
					block: start_id,
					instruction: first_position,
					memory: first_old,
					span: first.span,
				},
				StructuredOccurrence {
					block: end_id,
					instruction: 0,
					memory: last_old,
					span: last.span,
				},
			],
			outputs: vec![],
		});
	}
	Ok(())
}

#[allow(clippy::too_many_lines)] // Admission, rewrite, remap, and independent verification are sequential.
fn optimize(
	program: ssa::VerifiedProgram,
	options: StructuredQuantumOptions,
) -> Result<(ssa::VerifiedProgram, StructuredQuantumReport)> {
	if options.linear.max_window_operations == 0 {
		return Err(LanguageError::Budget("quantum window").into());
	}
	let nodes = program.blocks().iter().try_fold(0usize, |count, block| {
		count
			.checked_add(block.instructions.len())
			.ok_or(LanguageError::Budget("quantum nodes"))
	})?;
	let bytes = program
		.retained_bytes()
		.map_err(LanguageError::from)?
		.checked_mul(8)
		.and_then(|bytes| bytes.checked_add(nodes.checked_mul(2048)?))
		.ok_or(LanguageError::Budget("quantum storage"))?;
	let remaining = options
		.storage_bytes
		.checked_sub(bytes)
		.ok_or(LanguageError::Budget("quantum storage"))?;
	let options = StructuredQuantumOptions {
		linear: LinearOptions {
			max_bytes: options.linear.max_bytes.min(remaining),
			..options.linear
		},
		..options
	};
	let mut budget = Budget {
		used: 0,
		limit: options.work,
	};
	budget.charge(nodes)?;
	let mut constants = BTreeMap::new();
	for item in program
		.blocks()
		.iter()
		.flat_map(|block| &block.instructions)
	{
		if let (K::Constant(value), [result]) = (&item.kind, item.results.as_slice()) {
			constants.insert(result.id, *value);
		}
	}
	let snapshot = program.snapshot();
	let original = program;
	let mut program = original.program().clone();
	let mut report = StructuredQuantumReport {
		claim: crate::ScopedClaim::unchanged(crate::OptimizerSnapshot::Structured(snapshot)),
		before_gates: 0,
		after_gates: 0,
		windows: 0,
		identities_removed: 0,
		inverse_pairs: 0,
		resynthesized_windows: 0,
		work: 0,
		rewrites: Vec::new(),
	};
	let mut replacements = BTreeMap::new();
	let context = Context {
		slots: &program.slots,
		constants: &constants,
	};
	for block in &mut program.blocks {
		report.before_gates = report
			.before_gates
			.checked_add(
				block
					.instructions
					.iter()
					.filter(|item| matches!(item.kind, K::Gate { .. }))
					.count(),
			)
			.ok_or(LanguageError::Budget("quantum report"))?;
		transform_block(
			block,
			&context,
			options,
			&mut budget,
			&mut report,
			&mut replacements,
		)?;
		report.after_gates = report
			.after_gates
			.checked_add(
				block
					.instructions
					.iter()
					.filter(|item| matches!(item.kind, K::Gate { .. }))
					.count(),
			)
			.ok_or(LanguageError::Budget("quantum report"))?;
	}
	transform_straight_chains(
		&mut program.blocks,
		&context,
		&mut budget,
		&mut report,
		&mut replacements,
	)?;
	resolve::remap(&mut program, &replacements, &mut budget)?;
	report.work = budget.used;
	let compile = CompileLimits {
		storage_bytes: options.compile.storage_bytes.min(options.storage_bytes),
		..options.compile
	};
	let program = program.verify(compile).map_err(LanguageError::from)?;
	if report.rewrites.is_empty() {
		return Ok((original, report));
	}
	let kind = if report.identities_removed == 0
		&& report.inverse_pairs == 0
		&& !options.parity
		&& report.resynthesized_windows > 0
	{
		crate::PassClaim::ExactReplayed
	} else {
		crate::PassClaim::ExactAlgebra
	};
	report.claim = report.claim.changed(
		crate::OptimizerSnapshot::Structured(program.snapshot()),
		kind,
	);
	Ok((program, report))
}
impl Program<Verified> {
	/// Optimize independent straight-line quantum windows and reverify all SSA.
	/// Original syntax, sources and captures remain authoritative for export.
	/// # Errors
	/// Rejects exhausted work/storage/compile limits or failed independent verification.
	pub fn optimize_quantum(
		self,
		options: StructuredQuantumOptions,
	) -> Result<(Self, StructuredQuantumReport)> {
		let (mut program, report) = self.transform_ssa(|program| optimize(program, options))?;
		if report.claim().kind() != crate::PassClaim::Unchanged
			&& let Ok(step) = crate::PortableScopedClaim::from_scoped(*report.claim())
		{
			let _ = program.state.provenance.advance(step, None);
		}
		Ok((program, report))
	}
}
