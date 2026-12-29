//! Held remainders stay in the caller. A complete selection tuple feeds
//! one operation and only the updated tuple may accompany the remainders
//! into a put. Independent instructions can run between those steps.
use super::{
	Error, Instruction, K, LinearType, LinearValue, Origin, Owner, Ownership, Result, whole,
};
use crate::ssa::{
	CallArgument, Check, GateModifier, PowerFactor, Repetition, verify::tables::Modifiers,
};

impl<'a, R: Owner> Ownership<'a, R> {
	pub(super) fn checked_take(
		&mut self,
		take: &'a Instruction<R>,
		checks: &[Check],
		inputs: &[Origin<'a, R>],
	) -> Result<()> {
		let Some((held, selected)) = take.linear_results.split_at_checked(inputs.len()) else {
			return Err(Error::invalid("missing held results"));
		};
		if held.is_empty() || selected.is_empty() {
			return Err(Error::invalid("empty checked take"));
		}
		let mut counts = vec![0usize; inputs.len()];
		let mut selections = selected.iter().enumerate();
		for check in checks {
			let Check::Selection { register, indices } = check else {
				continue;
			};
			let Some(Origin::Whole(slot)) = inputs.get(*register) else {
				return Err(Error::invalid("selection requires a whole input"));
			};
			let count = counts
				.get_mut(*register)
				.ok_or_else(|| Error::invalid("unknown selection input"))?;
			*count = count
				.checked_add(1)
				.ok_or_else(|| Error::budget("selection count overflow"))?;
			let width = if indices.is_empty() {
				self.slot_width(*slot)?
			} else {
				1
			};
			let Some((position, def)) = selections.next() else {
				return Err(Error::invalid("missing selection result"));
			};
			if !whole(&def.ty, width) {
				return Err(Error::invalid("incorrect selected type"));
			}
			self.define(
				def.id,
				Origin::Selected {
					take,
					position,
					width,
				},
			)?;
		}
		if selections.next().is_some() {
			return Err(Error::invalid("extra selection result"));
		}
		for (position, ((input, def), count)) in inputs.iter().zip(held).zip(counts).enumerate() {
			let Origin::Whole(slot) = *input else {
				return Err(Error::invalid("invalid held input"));
			};
			if count == 0
				|| def.ty
					!= (LinearType::Held {
						width: self.slot_width(slot)?,
						count,
					}) {
				return Err(Error::invalid("wrong held type or unused input"));
			}
			self.define(
				def.id,
				Origin::Held {
					take,
					position,
					slot,
				},
			)?;
		}
		Ok(())
	}

	pub(super) fn checked_operation(
		&mut self,
		take: &'a Instruction<R>,
		item: &Instruction<R>,
		inputs: &[Origin<'a, R>],
	) -> Result<()> {
		let K::CheckedTake { checks } = &take.kind else {
			return Err(Error::invalid("missing checked take"));
		};
		let count = take
			.linear_results
			.len()
			.checked_sub(take.linear_operands.len());
		if count != Some(inputs.len()) || take.span != item.span || !matches_checks(item, checks) {
			return Err(Error::invalid("checked take disagrees with operation"));
		}
		for (position, (input, def)) in inputs.iter().zip(&item.linear_results).enumerate() {
			let Origin::Selected {
				take: group,
				position: index,
				width,
			} = input
			else {
				return Err(Error::invalid(
					"checked and unchecked operands in one operation",
				));
			};
			if !std::ptr::eq(*group, take) || *index != position || !whole(&def.ty, *width) {
				return Err(Error::invalid("misplaced or mixed checked selection"));
			}
			self.define(def.id, Origin::Updated { take, position })?;
		}
		Ok(())
	}

	pub(super) fn put_held(
		&mut self,
		inputs: &[Origin<'a, R>],
		results: &[LinearValue],
	) -> Result<()> {
		let Some(Origin::Held { take, .. }) = inputs.first() else {
			return Err(Error::invalid("missing held input"));
		};
		if take.linear_operands.len() != results.len() || take.linear_results.len() != inputs.len()
		{
			return Err(Error::invalid("incomplete held put"));
		}
		for (position, (input, def)) in inputs.iter().zip(results).enumerate() {
			let Origin::Held {
				take: group,
				position: index,
				slot,
			} = input
			else {
				return Err(Error::invalid("missing held remainder"));
			};
			if !std::ptr::eq(*group, *take) || *index != position {
				return Err(Error::invalid("wrong held remainder"));
			}
			self.result(def, Origin::Whole(*slot))?;
		}
		for (position, input) in inputs.iter().skip(results.len()).enumerate() {
			let Origin::Updated {
				take: group,
				position: index,
			} = input
			else {
				return Err(Error::invalid("put requires updated selections"));
			};
			if !std::ptr::eq(*group, *take) || *index != position {
				return Err(Error::invalid("wrong selection in held put"));
			}
		}
		Ok(())
	}
}

// Builtins resolve powers first. Calls first resolve signature arguments,
// including classical references, then powers, then external controls.
fn matches_checks<R: Owner>(item: &Instruction<R>, checks: &[Check]) -> bool {
	let mut remaining = checks.iter();
	let modifiers = match &item.kind {
		K::Gate { modifiers, .. } => R::modifiers(modifiers),
		K::Call {
			arguments,
			modifiers,
			..
		} => {
			for argument in arguments {
				match argument {
					CallArgument::Value(_) => {}
					CallArgument::Reference { place, .. } => {
						if !matches!(remaining.next(), Some(Check::Reference(actual)) if actual == place)
						{
							return false;
						}
					}
					CallArgument::Quantum => {
						if !matches!(remaining.next(), Some(Check::Selection { .. })) {
							return false;
						}
					}
				}
			}
			R::modifiers(modifiers)
		}
		_ => Modifiers::Gate(&[]),
	};
	let mut next = |id| matches!(remaining.next(), Some(Check::Power(actual)) if actual == id);
	let matches = match modifiers {
		Modifiers::Gate(items) => items.iter().all(|m| match m {
			GateModifier::Power(id) => next(id),
			_ => true,
		}),
		Modifiers::Call(call) => match &call.repeat {
			Repetition::Fixed(_) => true,
			Repetition::Loop(factors) => factors.iter().all(|factor| match factor {
				PowerFactor::Known(_) => true,
				PowerFactor::Value(id) => next(id),
			}),
		},
	};
	matches && remaining.all(|check| matches!(check, Check::Selection { .. }))
}
