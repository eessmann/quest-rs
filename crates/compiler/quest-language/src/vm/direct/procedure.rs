//! Acyclic calls have disjoint SSA values and local slots. Suspend just the
//! caller's block and the current invocation, even for large repeat counts.
use super::{
	Binding, Block, BlockId, Engine, Instruction, Interface, K, QuantumBackend, Registers,
	Resolved, RuntimeCause, RuntimeError, RuntimeValue, Type, Wires, classical,
};
use crate::{
	ssa::{CallArgument, Routine, SlotId},
	vm::{get_value, storage::addresses_overlap},
};
use std::{cell::RefCell, num::NonZeroUsize, rc::Rc};

pub(super) struct Cursor<'a> {
	pub block: &'a Block,
	pub registers: Registers,
	pub next: usize,
}

pub(super) struct Procedure<'a> {
	pub entry: BlockId,
	pub wires: Vec<Wires>,
	pub item: &'a Instruction,
	arguments: &'a [CallArgument],
	formals: &'a [SlotId],
	remaining: usize,
}

impl<'a, B: QuantumBackend> Engine<'a, B> {
	fn bind_values(
		&mut self,
		arguments: &[CallArgument],
		formals: &[SlotId],
	) -> Result<(), RuntimeError<B::Error>> {
		for (arg, slot) in arguments.iter().zip(formals) {
			let CallArgument::Value(value) = arg else {
				continue;
			};
			let binding = Binding::Owned(Rc::new(RefCell::new(Some(
				get_value(&self.frame, *value).map_err(|c| self.state.error(c))?,
			))));
			let target = self.frame.slots.get_mut(slot.index()).ok_or_else(|| {
				self.state
					.error(RuntimeCause::InvalidVerifiedProgram("parameter"))
			})?;
			*target = Some(binding);
		}
		Ok(())
	}

	fn distinct(
		&self,
		arguments: &[CallArgument],
		formals: &[SlotId],
	) -> Result<(), RuntimeError<B::Error>> {
		let references = arguments.iter().zip(formals).filter_map(|(arg, slot)| {
			let CallArgument::Reference { mutable, .. } = arg else {
				return None;
			};
			let Binding::Reference(address) = self.frame.slots.get(slot.index())?.as_ref()? else {
				return None;
			};
			Some((address, *mutable))
		});
		for (i, (left, mutable)) in references.clone().enumerate() {
			for (right, other) in references.clone().skip(i.saturating_add(1)) {
				if (mutable || other) && addresses_overlap(left, right) {
					return Err(self.state.error(RuntimeCause::Alias));
				}
			}
		}
		Ok(())
	}

	pub(super) fn procedure(
		&mut self,
		item: &'a Instruction,
		callee: &'a Routine,
		entry: BlockId,
		registers: &Registers,
		checked: Option<Resolved>,
	) -> Result<Option<Procedure<'a>>, RuntimeError<B::Error>> {
		let K::Call {
			arguments,
			modifiers,
			..
		} = &item.kind
		else {
			return Err(self.invalid("procedure"));
		};
		let formals = &callee.parameters;
		// A checked take already resolved references in source order.
		// Bind them once for this whole call, even for zero repetitions.
		let power = checked.as_ref().and_then(|group| group.power);
		let mut held = checked.map(|group| group.references.into_iter());
		for (arg, slot) in arguments.iter().zip(formals) {
			let CallArgument::Reference { place, .. } = arg else {
				continue;
			};
			let address = match &mut held {
				Some(held) => held
					.next()
					.ok_or_else(|| self.invalid("checked reference"))?,
				None => classical::resolve_place(
					&self.frame,
					place,
					&self.runnable.verified.program().slots,
				)
				.map_err(|c| self.state.error(c))?,
			};
			let target = self.frame.slots.get_mut(slot.index()).ok_or_else(|| {
				self.state
					.error(RuntimeCause::InvalidVerifiedProgram("parameter"))
			})?;
			*target = Some(Binding::Reference(address));
		}
		self.bind_values(arguments, formals)?;
		let count = if callee.result == Type::Void {
			let power = power
				.map_or_else(|| self.bind(modifiers), Ok)
				.map_err(|c| self.state.error(c))?;
			NonZeroUsize::new(power.count())
		} else {
			// Verification ties this positive count to the result definition.
			let count = item
				.results
				.first()
				.and_then(|v| self.runnable.verified.last_invocation(v.id))
				.ok_or_else(|| self.invalid("missing procedure count"))?;
			Some(count)
		};
		self.distinct(arguments, formals)?;
		let Some(count) = count else {
			self.finish(item, formals, None)?;
			return Ok(None);
		};
		let wires = registers
			.resolve(&item.linear_operands)
			.map_err(|c| self.state.error(c))?;
		Ok(Some(Procedure {
			entry,
			wires,
			item,
			arguments,
			formals,
			remaining: count.get().saturating_sub(1),
		}))
	}

	fn finish(
		&mut self,
		item: &Instruction,
		formals: &[SlotId],
		result: Option<RuntimeValue>,
	) -> Result<(), RuntimeError<B::Error>> {
		for slot in formals {
			let cell = self.frame.slots.get_mut(slot.index()).ok_or_else(|| {
				self.state
					.error(RuntimeCause::InvalidVerifiedProgram("parameter"))
			})?;
			*cell = None;
		}
		let results = result
			.into_iter()
			.chain(item.kind.memory().map(|_| RuntimeValue::Memory))
			.collect();
		classical::bind_results(&mut self.frame, item, results).map_err(|c| self.state.error(c))
	}

	pub(super) fn again(
		&mut self,
		call: &mut Procedure<'_>,
		result: Option<RuntimeValue>,
	) -> Result<bool, RuntimeError<B::Error>> {
		// A premature end is a failure at this call even when there are
		// further iterations. Never let a later return hide it.
		let missing = result.is_none()
			&& call
				.item
				.results
				.first()
				.is_some_and(|v| v.ty != Type::Memory);
		if call.remaining == 0 || missing {
			self.finish(call.item, call.formals, result)?;
			Ok(false)
		} else {
			call.remaining = call.remaining.saturating_sub(1);
			self.bind_values(call.arguments, call.formals)?;
			Ok(true)
		}
	}

	pub(super) fn enter(
		&mut self,
		entry: BlockId,
		wires: &[Wires],
	) -> Result<Cursor<'a>, RuntimeError<B::Error>> {
		if self.state.context.len() >= self.state.limits.call_frames {
			return Err(self.state.error(RuntimeCause::FrameLimit));
		}
		self.state.charge(1)?;
		let table = self.runnable.verified.program();
		let region = table
			.blocks
			.get(entry.index())
			.ok_or_else(|| self.invalid("entry"))?
			.region;
		for (slot, cell) in table.slots.iter().zip(&mut self.frame.slots) {
			if slot.region == region
				&& slot.interface != Interface::Parameter
				&& !matches!(slot.ty, Type::Qubit(_))
			{
				*cell = Some(Binding::Owned(Rc::new(RefCell::new(None))));
			}
		}
		self.block(entry, wires, vec![RuntimeValue::Memory])
	}
}
