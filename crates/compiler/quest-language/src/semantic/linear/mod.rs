//! Promote the admitted lowering form to block-local linear SSA.
use crate::semantic::draft;
use crate::semantic::draft::InstructionKind as Draft;
mod budget;
mod checked;
mod elements;
mod instruction;
mod order;
#[cfg(test)]
mod tests;

use super::{CompileLimits, SemanticError};
use crate::ssa::{Instruction, InstructionKind as K, LinearId, LinearType, LinearValue};
use crate::{
	SourceSpan,
	ssa::{self, Place, Slot, SlotId, Type, ValueId},
};
use budget::Values;
use std::collections::BTreeMap;

pub(super) fn promote(
	source: draft::Program,
	limits: CompileLimits,
) -> Result<ssa::Program, SemanticError> {
	let mut values = Values::new(&source, limits)?;
	let indices = source
		.blocks
		.iter()
		.flat_map(|b| &b.instructions)
		.filter_map(|inst| {
			let Draft::Constant(value) = inst.kind else {
				return None;
			};
			Some((
				inst.results.first()?.id,
				usize::try_from(value.to_i128().ok()?).ok()?,
			))
		})
		.collect::<BTreeMap<_, _>>();
	let mut interfaces = source
		.regions
		.iter()
		.map(|region| {
			region
				.parameters
				.iter()
				.copied()
				.filter(|id| {
					source
						.slots
						.get(id.index())
						.is_some_and(|s| matches!(s.ty, Type::Qubit(_)))
				})
				.collect::<Vec<_>>()
		})
		.collect::<Vec<_>>();
	for slot in &source.slots {
		if matches!(slot.ty, Type::Qubit(_)) && !slot.reference {
			interfaces
				.get_mut(slot.region.index())
				.ok_or_else(|| SemanticError::invalid("missing register interface"))?
				.push(slot.id);
		}
	}
	let mut blocks = Vec::with_capacity(source.blocks.len());
	for mut block in source.blocks {
		let region = source
			.regions
			.get(block.region.index())
			.ok_or_else(|| SemanticError::invalid("missing block region"))?;
		// In a void procedure, `end` exits just this invocation. Preserve
		// that behavior while reserving the linear End for program exit.
		if region.id != source.entry
			&& region.result == Type::Void
			&& !region.gate
			&& let Some(ssa::Terminator::End { memory }) = block.terminator
		{
			block.terminator = Some(ssa::Terminator::Return {
				value: None,
				memory,
			});
		}
		let builder = Builder {
			interface: interfaces
				.get(block.region.index())
				.ok_or_else(|| SemanticError::invalid("missing region interface"))?,
			values: &mut values,
			slots: &source.slots,
			indices: &indices,
			current: BTreeMap::new(),
			open: BTreeMap::new(),
			instructions: Vec::new(),
			memory: block
				.arguments
				.first()
				.ok_or_else(|| SemanticError::invalid("missing entry memory"))?
				.id,
		};
		blocks.push(builder.block(block, region.entry)?);
	}
	let mut program = ssa::Program {
		id: source.id,
		entry: source.entry,
		regions: source.regions,
		slots: source.slots,
		blocks,
	};
	values.thread_order(&mut program)?;
	Ok(program)
}

struct Builder<'a> {
	values: &'a mut Values,
	slots: &'a [Slot],
	interface: &'a [SlotId],
	indices: &'a BTreeMap<ValueId, usize>,
	current: BTreeMap<SlotId, LinearId>,
	open: BTreeMap<SlotId, elements::Take>,
	instructions: Vec<Instruction>,
	memory: ValueId,
}

const fn whole(width: usize) -> LinearType {
	if width == 1 {
		LinearType::Qubit
	} else {
		LinearType::Register {
			width,
			out: Vec::new(),
		}
	}
}

const fn operation(kind: K, span: Option<SourceSpan>) -> Instruction {
	Instruction {
		kind,
		span,
		results: Vec::new(),
		linear_results: Vec::new(),
		linear_operands: Vec::new(),
		order: None,
	}
}

impl Builder<'_> {
	fn width(&self, slot: SlotId) -> Result<usize, SemanticError> {
		if let Some(Slot {
			ty: Type::Qubit(width),
			..
		}) = self.slots.get(slot.index())
		{
			Ok(*width)
		} else {
			Err(SemanticError::invalid("expected a quantum slot"))
		}
	}

	fn block(
		mut self,
		source: draft::Block,
		entry: ssa::BlockId,
	) -> Result<ssa::Block, SemanticError> {
		let mut linear_arguments = Vec::new();
		for &slot in self.interface {
			if source.id != entry || self.slots.get(slot.index()).is_some_and(|s| s.reference) {
				let input = self.values.define(whole(self.width(slot)?))?;
				self.current.insert(slot, input.id);
				linear_arguments.push(input);
			}
		}
		for item in source.instructions {
			let span = item.span;
			self.instruction(item).map_err(|e| e.at(span))?;
		}
		self.restore_all()?;
		let linear_outputs = self
			.interface
			.iter()
			.map(|slot| {
				self.current
					.get(slot)
					.copied()
					.ok_or_else(|| SemanticError::invalid("missing outgoing register"))
			})
			.collect::<Result<Vec<_>, _>>()?;
		let mut terminator = source
			.terminator
			.ok_or_else(|| SemanticError::invalid("unterminated block"))?;
		let edge = |edge: &mut ssa::Edge| -> Result<(), SemanticError> {
			*edge
				.arguments
				.first_mut()
				.ok_or_else(|| SemanticError::invalid("missing edge memory"))? = self.memory;
			Ok(())
		};
		match &mut terminator {
			ssa::Terminator::End { memory } | ssa::Terminator::Return { memory, .. } => {
				*memory = self.memory;
			}
			ssa::Terminator::Jump(target) => edge(target)?,
			ssa::Terminator::Branch {
				then_edge,
				else_edge,
				..
			} => {
				edge(then_edge)?;
				edge(else_edge)?;
			}
		}
		Ok(ssa::Block {
			id: source.id,
			region: source.region,
			arguments: source.arguments,
			linear_arguments,
			instructions: self.instructions,
			terminator: Some(terminator),
			linear_outputs,
			predecessors: source.predecessors,
			sealed: source.sealed,
		})
	}

	fn instruction(&mut self, item: draft::Instruction) -> Result<(), SemanticError> {
		if item.results.iter().any(|r| matches!(r.ty, Type::Qubit(_))) {
			return Err(SemanticError::invalid(
				"a qubit cannot be loaded as a classical value",
			));
		}
		let (kind, places) = self.lower(item.kind);
		let call = matches!(kind, K::Call { .. });
		if call {
			// Only the call's own operands may be out at a call boundary.
			self.restore_all()?;
		}
		let mut op = operation(kind, item.span);
		op.results = item.results;
		if let Some(result) = op.results.last().filter(|result| result.ty == Type::Memory) {
			if op.kind.memory().is_some() {
				self.memory = result.id;
			} else {
				op.results.pop();
				// The discarded draft memory result must not leave a heap allocation
				// behind on every gate in the executable.
				if op.results.is_empty() {
					op.results = Vec::new();
				}
			}
		}
		self.values.instructions(1, op.results.len())?;
		if let K::Allocate { slot } = op.kind {
			let value = self.values.define(whole(self.width(slot)?))?;
			self.current.insert(slot, value.id);
			op.linear_results = vec![value];
		}
		if matches!(op.kind, K::Barrier { all: true }) {
			for &slot in self.interface {
				let (input, output) = self.apply(slot, None, op.span)?;
				op.linear_operands.push(input);
				op.linear_results.push(output);
			}
		} else if !places.is_empty() {
			let Some(wires) = self.known(&places) else {
				return self.checked(op, places);
			};
			for (slot, index) in wires {
				let (input, output) = self.apply(slot, index, op.span)?;
				op.linear_operands.push(input);
				op.linear_results.push(output);
			}
		}
		self.instructions.push(op);
		if call {
			self.restore_all()?;
		}
		Ok(())
	}

	fn apply(
		&mut self,
		slot: SlotId,
		index: Option<usize>,
		span: Option<SourceSpan>,
	) -> Result<(LinearId, LinearValue), SemanticError> {
		let width = self.width(slot)?;
		let (value, current) = if let Some(index) = index
			&& width > 1
		{
			(
				self.values.define(LinearType::Qubit)?,
				self.element(slot, index, span)?,
			)
		} else {
			self.restore(slot)?;
			(
				self.values.define(whole(width))?,
				self.current
					.get_mut(&slot)
					.ok_or_else(|| SemanticError::invalid("missing quantum operand"))?,
			)
		};
		let input = std::mem::replace(current, value.id);
		Ok((input, value))
	}
}
