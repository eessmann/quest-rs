//! Plan exact rewrites against the verified graph before assigning result IDs.
mod chains;
#[cfg(test)]
mod tests;

use super::{ResolvedGate, Result, StructuredQuantumOptions, StructuredQuantumReport, affine};
use crate::{
	Error, LanguageError, OptimizerSnapshot,
	structured::edit::{Editor, Graph, Item, Replacement, StructuredQuantumRewrite, Window},
};
use quest_language::ssa::{
	Block, BlockHandle, CoherentOperation, InstructionKind as K, RoutineBody,
};

// Keep the original instruction numbers while the chain proof examines
// the locally simplified block. No new gate is published at this stage.
enum Part {
	Boundary,
	Constant,
	Gates {
		positions: Vec<usize>,
		gates: Vec<ResolvedGate>,
	},
}

struct Plan {
	block: BlockHandle,
	parts: Vec<Part>,
}

impl Plan {
	fn windows(self) -> impl Iterator<Item = Window> {
		self.parts.into_iter().filter_map(move |part| {
			let Part::Gates { positions, gates } = part else {
				return None;
			};
			if gates.len() == positions.len() {
				return None;
			}
			Some(Window {
				block: self.block,
				positions,
				replacement: Replacement::Gates(gates),
				interface: None,
			})
		})
	}
}

fn plan_block<P: Graph>(
	handle: BlockHandle,
	editor: &mut Editor<'_, P>,
	mut options: StructuredQuantumOptions,
	summary: &mut StructuredQuantumReport,
) -> Result<(Plan, Option<ssa::BlockId>)> {
	let view = editor.block(handle)?;
	options.linear.max_bytes = options.linear.max_bytes.min(editor.remaining_storage());
	let mut parts = Vec::new();
	let mut input = view.items().peekable();
	while let Some(&(_, item)) = input.peek() {
		if !matches!(item, Item::Gate(_)) {
			match item {
				Item::Wiring => (),
				Item::Constant => parts.push(Part::Constant),
				_ => parts.push(Part::Boundary),
			}
			input.next();
			continue;
		}
		let mut positions = Vec::new();
		let mut gates = Vec::new();
		let mut has_constant = false;
		while gates.len() < options.linear.max_window_operations
			&& let Some(&(offset, item)) = input.peek()
		{
			if let Item::Gate(gate) = item {
				editor.work().charge(gate.wires.len())?;
				editor.work().charge(gate.arguments.len())?;
				positions.push(offset);
				gates.push(gate.clone());
			} else {
				match item {
					Item::Constant => has_constant = true,
					Item::Wiring => (),
					_ => break,
				}
			}
			input.next();
		}
		summary.windows = summary
			.windows
			.checked_add(1)
			.ok_or(LanguageError::Budget("quantum report"))?;
		let gates = affine::cancel(gates, editor.work(), summary)?;
		let gates = affine::resynthesize(&gates, options, editor.work(), summary)?;
		if gates.len() < positions.len() {
			// In the existing proof, literal constants precede a replacement.
			if has_constant {
				parts.push(Part::Constant);
			}
			parts.push(Part::Gates { positions, gates });
		} else {
			// An endpoint deletion must leave every other gate's ID untouched.
			for (position, gate) in positions.into_iter().zip(gates) {
				parts.push(Part::Gates {
					positions: vec![position],
					gates: vec![gate],
				});
			}
			if has_constant {
				parts.push(Part::Constant);
			}
		}
	}
	Ok((
		Plan {
			block: handle,
			parts,
		},
		view.source_definition,
	))
}

fn count<P: Graph>(program: &P, definitions: &BTreeSet<ssa::BlockId>) -> usize {
	let cfg = program
		.blocks()
		.iter()
		.flat_map(|b| &b.instructions)
		.filter(|item| matches!(item.kind, K::Gate { .. }))
		.count();
	bodies(program)
		.filter(|body| body.bindings.is_some_and(|id| definitions.contains(&id)))
		.fold(cfg, |n, body| {
			n.saturating_add(body.phase.len()).saturating_add(
				body.instructions
					.iter()
					.filter(|i| matches!(i.operation, CoherentOperation::Gate { .. }))
					.count(),
			)
		})
}

fn bodies<P: Graph>(program: &P) -> impl Iterator<Item = &ssa::CoherentBody> {
	program.routines().iter().filter_map(|r| match &r.body {
		RoutineBody::Coherent(body) if body.bindings.is_some() => Some(body),
		_ => None,
	})
}

fn optimize<P: Graph>(
	program: &P,
	options: StructuredQuantumOptions,
) -> Result<(P, StructuredQuantumReport)> {
	if options.linear.max_window_operations == 0 {
		return Err(LanguageError::Budget("quantum window").into());
	}
	// Reserve the pass-owned gate lists and control-flow traversal, including
	// copies of nested controls and operands. The editor separately charges its
	// own views, candidate, results and verifier against what remains.
	let nodes = program
		.blocks()
		.iter()
		.try_fold(program.blocks().len(), |n, b| {
			n.checked_add(b.instructions.len())
				.ok_or(Error::StorageLimit)
		})?;
	let nodes = bodies(program).try_fold(nodes, |n, b| {
		n.checked_add(b.instructions.len())
			.and_then(|n| n.checked_add(b.phase.len()))
			.ok_or(Error::StorageLimit)
	})?;
	let reserve = program
		.table_bytes()?
		.checked_mul(4)
		.and_then(|n| n.checked_add(nodes.checked_mul(2048)?))
		.ok_or(Error::StorageLimit)?;
	let mut compile = options.compile;
	compile.storage_bytes = compile.storage_bytes.min(
		options
			.storage_bytes
			.checked_sub(reserve)
			.ok_or(Error::StorageLimit)?,
	);
	let mut editor = Editor::literals(program, compile, options.work)?;
	editor.work().charge(nodes)?;
	let mut summary = StructuredQuantumReport::new(program.snapshot());
	let mut plans = Vec::with_capacity(program.blocks().len());
	// Edits retain binding blocks, so both counts can use the same
	// verified source coverage, including phase-only definitions.
	let mut definitions = BTreeSet::new();
	for block in program.blocks() {
		let handle = program.handle(block.id).ok_or(Error::InvalidId)?;
		let (plan, source_definition) = plan_block(handle, &mut editor, options, &mut summary)?;
		definitions.extend(source_definition);
		plans.push(plan);
	}
	let (plans, chains) = chains::cancel(program.blocks(), plans, editor.work())?;
	summary.inverse_pairs = summary
		.inverse_pairs
		.checked_add(chains.len())
		.ok_or(LanguageError::Budget("quantum report"))?;
	// Charge the final window traversal, both gate counts and report joins
	// before consuming the editor's shared budget.
	editor
		.work()
		.charge(nodes.checked_mul(4).ok_or(Error::WorkLimit)?)?;
	let windows = plans.into_iter().flat_map(Plan::windows).collect();
	let edited = editor.apply(windows)?;
	summary.before_gates = count(program, &definitions);
	summary.after_gates = count(&edited.program, &definitions);
	summary.work = edited.work;
	if !edited.rewrites.is_empty() {
		summary.claim = summary.claim.changed(
			OptimizerSnapshot::Structured(edited.program.snapshot()),
			summary.kind(options.parity),
		);
	}
	summary.rewrites = chains::combine(&chains, edited.rewrites)?;
	Ok((edited.program, summary))
}
use super::Budget;
use crate::{Program, Verified};
use quest_language::ssa;
use std::collections::BTreeSet;
pub(super) fn reaches_block<R, M>(
	blocks: &[Block<R, M>],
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
		if let Some(terminator) = block.terminator.as_ref() {
			let edges = terminator.edges();
			budget.charge(edges.len())?;
			pending.extend(edges.into_iter().map(|edge| edge.target));
		}
	}
	Ok(false)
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
		let (mut program, report) = self.transform_ssa(|program| optimize(&program, options))?;
		if report.claim().kind() != crate::PassClaim::Unchanged
			&& let Ok(step) = crate::PortableScopedClaim::from_scoped(*report.claim())
		{
			let _ = program.state.provenance.advance(step, None);
		}
		Ok((program, report))
	}
}

impl crate::structured::source::Invocation {
	#[cfg_attr(not(test), expect(dead_code, reason = "awaits consuming stage switch"))]
	pub(crate) fn optimize_quantum(
		&self,
		mut options: StructuredQuantumOptions,
	) -> Result<(Self, StructuredQuantumReport)> {
		options.compile.storage_bytes = options.compile.storage_bytes.min(options.storage_bytes);
		options.compile = self
			.edit_limits(options.compile)
			.map_err(LanguageError::from)?;
		options.storage_bytes = options.compile.storage_bytes;
		self.transform(|owner| optimize(owner, options))
	}
}
