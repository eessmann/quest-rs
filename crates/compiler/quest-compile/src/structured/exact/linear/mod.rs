//! Plan exact rewrites against the verified graph before assigning result IDs.
mod chains;
#[cfg(test)]
mod tests;

use super::{ResolvedGate, Result, StructuredQuantumOptions, StructuredQuantumReport, affine};
use crate::{
	Error, LanguageError, OptimizerSnapshot,
	structured::edit::{self, Editor, Replacement, Rewrite, Window},
};
use quest_language::ssa::{
	BlockHandle,
	linear::{Block, InstructionKind as K, VerifiedProgram},
};

// The publisher still stores memory IDs until the linear switch.
pub struct Report {
	pub summary: StructuredQuantumReport,
	pub rewrites: Vec<Rewrite>,
}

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
			let gates = gates
				.into_iter()
				.map(|g| edit::ResolvedGate {
					gate: g.gate,
					arguments: g.arguments,
					parameters: g.parameters,
					wires: g.wires,
					controls: g.controls,
					inverse: g.inverse,
					span: g.span,
				})
				.collect();
			Some(Window {
				block: self.block,
				positions,
				replacement: Replacement::Gates(gates),
				interface: None,
			})
		})
	}
}

fn plan_block(
	block: &Block,
	handle: BlockHandle,
	editor: &mut Editor<'_>,
	mut options: StructuredQuantumOptions,
	summary: &mut StructuredQuantumReport,
) -> Result<Plan> {
	let view = editor.block(handle)?;
	options.linear.max_bytes = options.linear.max_bytes.min(editor.remaining_storage());
	let mut parts = Vec::new();
	let mut input = block.instructions.iter().enumerate().peekable();
	while let Some(&(start, item)) = input.peek() {
		if view.gate(start).is_none() {
			match item.kind {
				K::Take { .. } | K::Put => (),
				K::Constant(_) => parts.push(Part::Constant),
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
			if let Some(gate) = view.gate(offset) {
				editor.work().charge(gate.wires.len())?;
				editor.work().charge(gate.arguments.len())?;
				positions.push(offset);
				gates.push(ResolvedGate {
					gate: gate.gate,
					arguments: gate.arguments.clone(),
					parameters: gate.parameters.clone(),
					wires: gate.wires.clone(),
					controls: gate.controls.clone(),
					inverse: gate.inverse,
					span: gate.span,
					places: Vec::new(),
				});
			} else {
				match item.kind {
					K::Constant(_) => has_constant = true,
					K::Take { .. } | K::Put => (),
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
	Ok(Plan {
		block: handle,
		parts,
	})
}

pub fn optimize(
	program: &VerifiedProgram,
	options: StructuredQuantumOptions,
) -> Result<(VerifiedProgram, Report)> {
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
	let reserve = program
		.retained_bytes()
		.map_err(LanguageError::from)?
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
	let mut editor = Editor::new(program, &[], compile, options.work)?;
	editor.work().charge(nodes)?;
	let mut summary = StructuredQuantumReport::new(program.snapshot());
	let mut plans = Vec::with_capacity(program.blocks().len());
	for block in program.blocks() {
		let handle = program.block_handle(block.id).ok_or(Error::InvalidId)?;
		plans.push(plan_block(
			block,
			handle,
			&mut editor,
			options,
			&mut summary,
		)?);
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
	let count = |p: &VerifiedProgram| {
		p.blocks()
			.iter()
			.flat_map(|b| &b.instructions)
			.filter(|item| matches!(item.kind, K::Gate { .. }))
			.count()
	};
	summary.before_gates = count(program);
	summary.after_gates = count(&edited.program);
	summary.work = edited.work;
	if !edited.rewrites.is_empty() {
		summary.claim = summary.claim.changed(
			OptimizerSnapshot::Structured(edited.program.snapshot()),
			summary.kind(options.parity),
		);
	}
	Ok((
		edited.program,
		Report {
			summary,
			rewrites: chains::combine(&chains, edited.rewrites)?,
		},
	))
}
