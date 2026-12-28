//! A call to the same entry can acquire a different meaning after a rewrite.
//! CFG bodies are compared block by block. Until compositional costs exist,
//! require unchanged coherent bodies, including definitions without a block.
use quest_language::ssa::{
	CoherentBody, CoherentOperation as Op, RoutineAngle as Angle, RoutineBinding as Binding,
	RoutineBody, VerifiedRoutineProgram as Owner,
};
use std::sync::Arc;

fn same<T>(first: &[T], second: &[T], equal: impl Fn(&T, &T) -> bool) -> bool {
	first.len() == second.len() && first.iter().zip(second).all(|(x, y)| equal(x, y))
}

fn angle(first: &Angle, second: &Angle) -> bool {
	match (first, second) {
		(Angle::Value(x), Angle::Value(y)) => x == y,
		(
			Angle::Bound {
				radians: x,
				target: t,
			},
			Angle::Bound {
				radians: y,
				target: u,
			},
		) => x.to_bits() == y.to_bits() && t == u,
		// Structural equality on opaque expressions can equate opposite signed zeros.
		(Angle::Expression(x), Angle::Expression(y)) => x.is_exact() && y.is_exact() && x == y,
		_ => false,
	}
}

fn binding(first: &Binding, second: &Binding) -> bool {
	first.routine == second.routine
		&& first.wires == second.wires
		&& same(&first.angles, &second.angles, angle)
}

fn operation(first: &Op, second: &Op) -> bool {
	match (first, second) {
		(Op::Gate { gate: x, angles: s }, Op::Gate { gate: y, angles: t }) => {
			x == y && same(s, t, angle)
		}
		(
			Op::Matrix {
				capture: x,
				admission: s,
			},
			Op::Matrix {
				capture: y,
				admission: t,
			},
		) => {
			x == y
				&& s.residual.to_bits() == t.residual.to_bits()
				&& s.tolerance.to_bits() == t.tolerance.to_bits()
		}
		(Op::Fence, Op::Fence) => true,
		(Op::Call(x), Op::Call(y)) => binding(x, y),
		(
			Op::Conjugation {
				outside: x,
				middle: s,
			},
			Op::Conjugation {
				outside: y,
				middle: t,
			},
		) => binding(x, y) && binding(s, t),
		(
			Op::Select {
				selector: selector_a,
				zero: x,
				one: s,
			},
			Op::Select {
				selector: selector_b,
				zero: y,
				one: t,
			},
		) => selector_a == selector_b && binding(x, y) && binding(s, t),
		_ => false,
	}
}

fn coherent(first: &CoherentBody, second: &CoherentBody) -> bool {
	first.bindings == second.bindings
		&& first.linear_arguments == second.linear_arguments
		&& first.linear_outputs == second.linear_outputs
		&& same(&first.phase, &second.phase, |x, y| {
			x.before_instruction == y.before_instruction
				&& x.repeat == y.repeat
				&& x.span == y.span
				&& x.adjoint == y.adjoint
				&& angle(&x.angle, &y.angle)
		})
		&& same(&first.instructions, &second.instructions, |x, y| {
			x.span == y.span
				&& x.modifiers == y.modifiers
				&& x.linear_operands == y.linear_operands
				&& x.linear_results == y.linear_results
				&& operation(&x.operation, &y.operation)
		})
}

pub(super) fn compatible(first: &Owner, second: &Owner) -> bool {
	let x = first.captures();
	let y = second.captures();
	let left = first.program();
	let right = second.program();
	Arc::ptr_eq(&x.scalars, &y.scalars)
		&& Arc::ptr_eq(&x.exact, &y.exact)
		&& Arc::ptr_eq(&x.quantum, &y.quantum)
		&& left.entry == right.entry
		&& left.slots == right.slots
		&& left.blocks.len() == right.blocks.len()
		&& same(&left.routines, &right.routines, |x, y| {
			x.id == y.id
				&& x.kind == y.kind
				&& x.name == y.name
				&& x.result == y.result
				&& x.parameters == y.parameters
				&& match (&x.body, &y.body) {
					(
						RoutineBody::ControlFlow { entry: s },
						RoutineBody::ControlFlow { entry: t },
					) => s == t,
					(RoutineBody::Coherent(s), RoutineBody::Coherent(t)) => {
						coherent(s, t)
							&& s.bindings.is_none_or(|id| {
								left.blocks.get(id.index()) == right.blocks.get(id.index())
							})
					}
					_ => false,
				}
		})
}
