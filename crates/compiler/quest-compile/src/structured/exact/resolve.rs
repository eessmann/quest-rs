//! Normalize modifiers before exact matching.
use quest_language::{GateKind as G, ssa::GateModifier as M};
pub fn normalize(gate: G, modifiers: &[M]) -> Option<(G, Vec<bool>, bool)> {
	let mut inverse = false;
	let mut controls = vec![];
	for modifier in modifiers {
		match modifier {
			M::Inverse | M::Adjoint => inverse = !inverse,
			M::Control { positive, count } => {
				controls.extend(std::iter::repeat_n(*positive, *count));
			}
			M::Power(_) => return None,
		}
	}
	controls.extend(std::iter::repeat_n(
		true,
		gate.definition().intrinsic_controls,
	));
	let (gate, inverse) = canonical(gate, inverse);
	Some((gate, controls, inverse))
}

pub(super) const fn canonical(gate: G, mut inverse: bool) -> (G, bool) {
	let gate = match gate {
		G::Cx | G::Ccx => G::X,
		G::Cy => G::Y,
		G::Cz => G::Z,
		G::Sdg => {
			inverse = !inverse;
			G::S
		}
		G::Tdg => {
			inverse = !inverse;
			G::T
		}
		G::Sxdg => {
			inverse = !inverse;
			G::Sx
		}
		value => value,
	};
	if self_inverse(gate) {
		inverse = false;
	}
	(gate, inverse)
}
pub(super) const fn self_inverse(gate: G) -> bool {
	matches!(
		gate.definition().adjoint,
		quest_language::gates::Adjoint::SelfInverse
	)
}
