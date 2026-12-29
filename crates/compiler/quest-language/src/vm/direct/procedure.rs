//! Acyclic calls have disjoint SSA values and local slots. Suspend just the
//! caller's block and the current invocation, even for large repeat counts.
use super::{
	Binding, BlockId, Checked, Engine, Instruction, Interface, K, Registers, RuntimeCause,
	RuntimeError, RuntimeValue, Type, classical, prepared::AdmissionEvent,
};
use crate::{
	ssa::{CallArgument, Routine, SlotId},
	vm::storage::addresses_overlap,
};
use std::num::NonZeroUsize;

// The call has already bound each value and resolved every forwarded
// reference. Use the original slot as the origin even when it is vacant.
fn argument<E>(frame: &super::Frame, slot: SlotId) -> Result<AdmissionEvent<'_>, RuntimeCause<E>> {
	use RuntimeCause::InvalidVerifiedProgram as invalid;
	match frame.slots.get(slot.index()) {
		Some(Binding::Owned(RuntimeValue::Scalar(value))) => {
			Ok(AdmissionEvent::ProcedureValue(std::slice::from_ref(value)))
		}
		Some(Binding::Owned(RuntimeValue::Array(span))) => Ok(AdmissionEvent::ProcedureValue(
			frame
				.data
				.get(span.range())
				.ok_or(invalid("array argument"))?,
		)),
		Some(Binding::Reference(address)) => {
			let Some(Binding::Owned(root)) = frame.slots.get(address.root) else {
				return Err(invalid("slot root"));
			};
			let start = address
				.span
				.start
				.checked_sub(root.span().start)
				.ok_or(invalid("reference range"))?;
			Ok(AdmissionEvent::ProcedureReference {
				slot: address.root,
				start,
				len: address.span.len,
			})
		}
		_ => Err(invalid("parameter binding")),
	}
}

pub(super) struct Cursor {
	pub block: BlockId,
	pub previous: crate::vm::execution::registers::Window,
	pub next: usize,
}

pub(super) struct Procedure {
	pub entry: BlockId,
	remaining: usize,
}

impl<'a, B: super::Mode<'a>> Engine<'a, '_, B> {
	fn bind_values(
		&mut self,
		arguments: &[CallArgument],
		formals: &[SlotId],
	) -> Result<(), RuntimeError<B::Error>> {
		for (arg, slot) in arguments.iter().zip(formals) {
			let CallArgument::Value(value) = arg else {
				continue;
			};
			self.frame
				.bind(*slot, *value)
				.map_err(|c| self.state.error(c))?;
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
			let Binding::Reference(address) = self.frame.slots.get(slot.index())? else {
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
		item: &Instruction,
		callee: &Routine,
		entry: BlockId,
		checked: Option<Checked>,
		registers: &Registers,
	) -> Result<Option<Procedure>, RuntimeError<B::Error>> {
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
		let power = checked.and_then(|group| group.power);
		let mut held = checked.map(|_| self.scratch.references.iter().copied());
		for (arg, slot) in arguments.iter().zip(formals) {
			let CallArgument::Reference { place, .. } = arg else {
				continue;
			};
			let address = match &mut held {
				Some(held) => held
					.next()
					.ok_or_else(|| self.invalid("checked reference"))?,
				None => classical::resolve_place(
					self.frame,
					place,
					&self.runnable.verified.program().slots,
				)
				.map_err(|c| self.state.error(c))?,
			};
			let target = self.frame.slots.get_mut(slot.index()).ok_or_else(|| {
				self.state
					.error(RuntimeCause::InvalidVerifiedProgram("parameter"))
			})?;
			*target = Binding::Reference(address);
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
		if !B::REPLAY {
			self.distinct(arguments, formals)?;
		}
		if B::OBSERVE && self.mode.observing() {
			self.mode.observe(AdmissionEvent::Procedure(
				count.map_or(0, NonZeroUsize::get),
			));
			for (arg, &slot) in arguments.iter().zip(formals) {
				if !self.mode.observing() {
					break;
				}
				if !matches!(arg, CallArgument::Quantum) {
					self.mode
						.observe(argument(self.frame, slot).map_err(|c| self.state.error(c))?);
				}
			}
			for &id in &item.linear_operands {
				if !self.mode.observing() {
					break;
				}
				let wire = registers.get(id).map_err(|c| self.state.error(c))?;
				self.mode.observe(AdmissionEvent::Operand {
					base: wire.base,
					width: wire.width,
				});
			}
		}
		let Some(count) = count else {
			self.finish(item, None)?;
			return Ok(None);
		};
		Ok(Some(Procedure {
			entry,
			remaining: count.get().saturating_sub(1),
		}))
	}

	fn finish(
		&mut self,
		item: &Instruction,
		result: Option<RuntimeValue>,
	) -> Result<(), RuntimeError<B::Error>> {
		let results = result
			.into_iter()
			.chain(item.kind.memory().map(|_| RuntimeValue::Memory));
		classical::bind_results(self.frame, item, results).map_err(|c| self.state.error(c))
	}

	pub(super) fn again(
		&mut self,
		call: &mut Procedure,
		item: &Instruction,
		result: Option<RuntimeValue>,
	) -> Result<bool, RuntimeError<B::Error>> {
		// A premature end is a failure at this call even when there are
		// further iterations. Never let a later return hide it.
		let missing =
			result.is_none() && item.results.first().is_some_and(|v| v.ty != Type::Memory);
		// A returned start proves that this invocation did not write to
		// its caller's storage. With fixed arguments, reset locals and no
		// quantum feedback the next invocation has the same result.
		// Skip full successes only.
		if let Some(start) = self.mode.returned()
			&& !missing
			&& call.remaining != 0
		{
			let debit = self
				.state
				.steps
				.checked_sub(start)
				.and_then(NonZeroUsize::new)
				.ok_or_else(|| self.invalid("procedure debit"))?;
			let complete = call.remaining.min(self.state.remaining() / debit);
			let amount = complete
				.checked_mul(debit.get())
				.ok_or_else(|| self.invalid("procedure steps"))?;
			self.state.charge::<B>(amount)?;
			call.remaining = call.remaining.saturating_sub(complete);
		}
		if call.remaining == 0 || missing {
			self.finish(item, result)?;
			Ok(false)
		} else {
			call.remaining = call.remaining.saturating_sub(1);
			let K::Call {
				arguments, region, ..
			} = &item.kind
			else {
				return Err(self.invalid("caller"));
			};
			let callee = self
				.runnable
				.verified
				.program()
				.routine(*region)
				.ok_or_else(|| self.invalid("callee"))?;
			self.bind_values(arguments, &callee.parameters)?;
			Ok(true)
		}
	}

	pub(super) fn enter(
		&mut self,
		entry: BlockId,
		registers: &mut Registers,
	) -> Result<Cursor, RuntimeError<B::Error>> {
		if !B::REPLAY && self.state.context.len() >= self.state.limits.call_frames {
			return Err(self.state.error(RuntimeCause::FrameLimit));
		}
		self.state.charge::<B>(1)?;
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
				cell.reset();
			}
		}
		self.frame.pending.clear();
		self.frame.pending.push(RuntimeValue::Memory);
		self.block(entry, registers)
	}
}
