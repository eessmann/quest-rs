//! Substitute classical CSE results, including the repeated operands of
//! a checked take and its operation. Each replacement is the first retained
//! occurrence in a block, so substitutions cannot form chains.
use quest_language::ssa::{CallArgument, Check, InstructionKind as K, Terminator, ValueId};
use std::collections::BTreeMap;

type Substitutions = BTreeMap<ValueId, ValueId>;

fn replace(map: &Substitutions) -> impl Fn(&mut ValueId) + Copy {
	|id| {
		if let Some(value) = map.get(id) {
			*id = *value;
		}
	}
}
pub(super) fn instruction<R: super::Flow>(
	kind: &mut super::Kind<R>,
	map: &Substitutions,
	budget: &mut super::Budget,
) -> Result<(), super::SemanticError> {
	let value = replace(map);
	match kind {
		K::Unary { value: id, .. } | K::Cast { value: id, .. } | K::GateParameter { value: id } => {
			value(id);
		}
		K::Binary { left, right, .. } => {
			value(left);
			value(right);
		}
		K::Array { values }
		| K::Builtin {
			arguments: values, ..
		} => values.iter_mut().for_each(value),
		K::Index { value: id, index } => {
			value(id);
			value(index);
		}
		K::RangeAdvance { current, step, end } => {
			value(current);
			value(step);
			value(end);
		}
		K::Assert { condition, .. } => value(condition),
		K::Load { place, .. } => place.indices.iter_mut().for_each(value),
		K::Store {
			place, value: id, ..
		} => {
			value(id);
			place.indices.iter_mut().for_each(value);
		}
		K::CheckedTake { checks } => {
			for check in checks {
				budget.tick()?;
				match check {
					Check::Power(id) => value(id),
					Check::Selection { indices, .. } => indices.iter_mut().for_each(value),
					Check::Reference(place) => place.indices.iter_mut().for_each(value),
				}
			}
		}
		K::Call {
			arguments,
			modifiers,
			..
		} => {
			for arg in arguments {
				match arg {
					CallArgument::Value(id) => value(id),
					CallArgument::Reference { place, .. } => {
						place.indices.iter_mut().for_each(value);
					}
					CallArgument::Quantum => {}
				}
			}
			R::rewrite_powers(modifiers, value, budget)?;
		}
		K::Gate {
			arguments,
			modifiers,
			..
		} => {
			arguments.iter_mut().for_each(value);
			R::rewrite_powers(modifiers, value, budget)?;
		}
		// Storage versions are never eligible for substitution.
		K::Constant(_)
		| K::Capture { .. }
		| K::Input { .. }
		| K::AllocateArray { .. }
		| K::Allocate { .. }
		| K::Take { .. }
		| K::Put
		| K::PutHeld
		| K::Measure
		| K::Reset
		| K::Payload { .. }
		| K::Barrier { .. } => {}
	}
	Ok(())
}
pub(super) fn terminator(term: &mut Terminator, map: &Substitutions) {
	let value = replace(map);
	match term {
		Terminator::Jump(edge) => edge.arguments.iter_mut().for_each(value),
		Terminator::Branch {
			condition,
			then_edge,
			else_edge,
		} => {
			value(condition);
			then_edge.arguments.iter_mut().for_each(value);
			else_edge.arguments.iter_mut().for_each(value);
		}
		Terminator::Return { value: id, .. } => id.iter_mut().for_each(value),
		Terminator::End { .. } => {}
	}
}
