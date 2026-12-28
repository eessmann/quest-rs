//! Rename every definition and use in a selected CFG, including references
//! hidden in checked takes, order tokens and terminators.
use super::{Rebase, Result, Source};
use crate::{
	semantic::SemanticError,
	ssa::{
		self, BlockId, CallArgument, CallModifiers, Check, InstructionKind as K, Place,
		PowerFactor, RepeatCount, Repetition, RoutineId, Terminator, ValueId,
		bindings::{Action, BlockSource, Site, Target},
	},
};

pub(super) type Block = ssa::Block<RoutineId, CallModifiers<Repetition>>;

impl<'a> Source<'a> {
	pub(super) fn checkpoints(self, id: BlockId) -> Option<&'a BlockSource> {
		self.program.source.get(id.index()).and_then(Option::as_ref)
	}
}

impl Rebase<'_> {
	// The path's block and instruction numbers belong to the original
	// source. Only the SSA references and source spans are program-local.
	pub(super) fn checkpoints(
		&mut self,
		source: Source<'_>,
		id: BlockId,
	) -> Result<Option<BlockSource>> {
		let Some(mut record) = source.checkpoints(id).cloned() else {
			return Ok(None);
		};
		record.routine = self.routine(source, record.routine)?;
		for step in record.path.iter_mut().flat_map(|block| &mut block.steps) {
			step.span = self.span(source, step.span)?;
			self.action(source, &mut step.action)
				.map_err(|e| e.at(step.span))?;
		}
		Ok(Some(record))
	}

	fn action(&self, source: Source<'_>, action: &mut Action) -> Result<()> {
		let places = match action {
			Action::Scalar(result) => {
				*result = self.value(source, *result)?;
				return Ok(());
			}
			Action::Barrier(places) => places,
			Action::Quantum {
				target,
				arguments,
				operands,
				site,
			} => {
				if let Site::Edited(edit) = site {
					for id in &mut edit.radians {
						*id = self.value(source, *id)?;
					}
				}
				if let Target::Call(id) = target {
					*id = self.routine(source, *id)?;
				}
				for id in arguments {
					*id = self.value(source, *id)?;
				}
				operands
			}
		};
		for place in places {
			self.place(source, place)?;
		}
		Ok(())
	}

	pub(super) fn block_id(&self, source: Source<'_>, id: BlockId) -> Result<BlockId> {
		self.blocks
			.get(&(source.snapshot, id))
			.copied()
			.ok_or_else(|| SemanticError::invalid("foreign or missing block"))
	}
	pub(super) fn value(&self, source: Source<'_>, id: ValueId) -> Result<ValueId> {
		self.values
			.get(&(source.snapshot, id))
			.copied()
			.ok_or_else(|| SemanticError::invalid("foreign or missing SSA value"))
	}

	pub(super) fn block(
		&mut self,
		source: Source<'_>,
		input: &Block,
		selection: Option<&super::prune::Selection>,
	) -> Result<Block> {
		let mut block = input.clone();
		if let Some(selection) = selection {
			selection.apply(&mut block)?;
		}
		block.id = self.block_id(source, block.id)?;
		block.region = self.routine(source, block.region)?;
		for predecessor in &mut block.predecessors {
			*predecessor = self.block_id(source, *predecessor)?;
		}
		for value in &mut block.arguments {
			value.id = self.value(source, value.id)?;
		}
		for value in &mut block.linear_arguments {
			value.id = self.linear(source, value.id)?;
		}
		for item in &mut block.instructions {
			item.span = self.span(source, item.span)?;
			self.instruction(source, &mut item.kind)
				.map_err(|e| e.at(item.span))?;
			for value in &mut item.results {
				value.id = self.value(source, value.id)?;
			}
			for id in &mut item.linear_operands {
				*id = self.linear(source, *id).map_err(|e| e.at(item.span))?;
			}
			for value in &mut item.linear_results {
				value.id = self.linear(source, value.id).map_err(|e| e.at(item.span))?;
			}
			if let Some(order) = &mut item.order {
				order.input = self
					.linear(source, order.input)
					.map_err(|e| e.at(item.span))?;
				order.output = self
					.linear(source, order.output)
					.map_err(|e| e.at(item.span))?;
			}
		}
		for id in &mut block.linear_outputs {
			*id = self.linear(source, *id)?;
		}
		if let Some(term) = &mut block.terminator {
			let edge = |edge: &mut ssa::Edge| -> Result<()> {
				edge.target = self.block_id(source, edge.target)?;
				for id in &mut edge.arguments {
					*id = self.value(source, *id)?;
				}
				Ok(())
			};
			match term {
				Terminator::Jump(next) => edge(next)?,
				Terminator::Branch {
					condition,
					then_edge,
					else_edge,
				} => {
					*condition = self.value(source, *condition)?;
					edge(then_edge)?;
					edge(else_edge)?;
				}
				Terminator::Return { memory, value } => {
					*memory = self.value(source, *memory)?;
					if let Some(id) = value {
						*id = self.value(source, *id)?;
					}
				}
				Terminator::End { memory } => *memory = self.value(source, *memory)?,
			}
		}
		Ok(block)
	}

	fn place(&self, source: Source<'_>, place: &mut Place) -> Result<()> {
		place.slot = self.slot(source, place.slot)?;
		for id in &mut place.indices {
			*id = self.value(source, *id)?;
		}
		Ok(())
	}

	fn arguments(&self, source: Source<'_>, arguments: &mut [CallArgument]) -> Result<()> {
		for arg in arguments {
			match arg {
				CallArgument::Quantum => (),
				CallArgument::Value(id) => *id = self.value(source, *id)?,
				CallArgument::Reference { place, .. } => self.place(source, place)?,
			}
		}
		Ok(())
	}

	fn repetition(
		&self,
		source: Source<'_>,
		repeat: &mut Repetition,
		view: RepeatCount,
	) -> Result<()> {
		match repeat {
			Repetition::Fixed(n) => *n = n.checked_mul(view.get())?,
			Repetition::Loop(factors) => {
				// Checked takes refer to the same IDs, in this order, even
				// after a known zero. Preserve every occurrence.
				for factor in &mut *factors {
					if let PowerFactor::Value(id) = factor {
						*id = self.value(source, *id)?;
					}
				}
				if view != RepeatCount::ONE {
					let count = i128::try_from(view.get())
						.map_err(|_| SemanticError::budget("procedure repeat"))?;
					factors.push(PowerFactor::Known(count));
				}
			}
		}
		Ok(())
	}

	fn checks(&self, source: Source<'_>, checks: &mut [Check]) -> Result<()> {
		for check in checks {
			match check {
				Check::Selection { indices, .. } => {
					for index in indices {
						*index = self.value(source, *index)?;
					}
				}
				Check::Power(id) => *id = self.value(source, *id)?,
				Check::Reference(place) => self.place(source, place)?,
			}
		}
		Ok(())
	}

	fn instruction(
		&mut self,
		source: Source<'_>,
		kind: &mut K<RoutineId, CallModifiers<Repetition>>,
	) -> Result<()> {
		let value = |id: &mut ValueId| -> Result<()> {
			*id = self.value(source, *id)?;
			Ok(())
		};
		match kind {
			K::Constant(_)
			| K::Take { .. }
			| K::Put
			| K::PutHeld
			| K::Measure
			| K::Reset
			| K::Barrier { .. } => (),
			K::Payload { capture } => *capture = self.bank.quantum(source, *capture)?,
			K::Unary { value: id, .. }
			| K::Cast { value: id, .. }
			| K::GateParameter { value: id } => value(id)?,
			K::Binary { left, right, .. }
			| K::Index {
				value: left,
				index: right,
			} => {
				value(left)?;
				value(right)?;
			}
			K::Array { values }
			| K::Builtin {
				arguments: values, ..
			} => values.iter_mut().try_for_each(value)?,
			K::Capture { index, .. } => *index = self.bank.scalar(source, *index)?,
			K::RangeAdvance { current, step, end } => {
				value(current)?;
				value(step)?;
				value(end)?;
			}
			K::Assert {
				condition, memory, ..
			} => {
				value(condition)?;
				value(memory)?;
			}
			K::Input { slot, memory } | K::AllocateArray { slot, memory } => {
				*slot = self.slot(source, *slot)?;
				value(memory)?;
			}
			K::Allocate { slot } => *slot = self.slot(source, *slot)?,
			K::Load { place, memory } => {
				self.place(source, place)?;
				value(memory)?;
			}
			K::Store {
				place,
				value: id,
				memory,
				..
			} => {
				self.place(source, place)?;
				value(id)?;
				value(memory)?;
			}
			K::CheckedTake { checks } => self.checks(source, checks)?,
			K::Gate {
				arguments,
				modifiers,
				..
			} => {
				arguments.iter_mut().try_for_each(value)?;
				self.repetition(source, &mut modifiers.repeat, RepeatCount::ONE)?;
			}
			K::Call {
				region,
				arguments,
				modifiers,
				memory,
			} => {
				let view = if source.snapshot.is_some() {
					RepeatCount::ONE
				} else {
					self.plan
						.procedures
						.get(&region.index())
						.copied()
						.unwrap_or_default()
				};
				self.repetition(source, &mut modifiers.repeat, view)?;
				*region = self.routine(source, *region)?;
				if let Some(id) = memory {
					value(id)?;
				}
				self.arguments(source, arguments)?;
			}
		}
		Ok(())
	}
}
