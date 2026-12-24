#![allow(
	clippy::arithmetic_side_effects,
	clippy::indexing_slicing,
	clippy::suboptimal_flops,
	reason = "Power-of-two dimensions and complete simultaneous storage/work are admitted before indexed tree construction"
)]
use crate::replay::{ReplayGate, ReplayKind};
use crate::{Error, Result};

/// Replay the canonical amplitude-tree unitary from an immutable coefficient source.
///
/// The callback supplies the normalized Walsh coefficient at `(depth, is_z,
/// gray_index)`. Source ownership, coefficient validation and total replay work
/// must be admitted by the caller before execution. This helper allocates no
/// tables or gate stream and uses the same order as `AmplitudePreparation`.
/// A callback or visitor failure can occur after earlier gates were emitted.
/// # Errors
/// Rejects nonfinite phase, index/count overflow or nonfinite coefficients, and
/// propagates callback/visitor failures without rollback.
pub fn visit_preparation_gates(
	qubits: usize,
	phase: f64,
	adjoint: bool,
	coefficient: &mut dyn FnMut(usize, bool, usize) -> Result<f64>,
	visitor: &mut dyn FnMut(ReplayGate) -> Result<()>,
) -> Result<()> {
	let dimension = 1usize
		.checked_shl(u32::try_from(qubits).map_err(|_| Error::Budget("preparation width"))?)
		.ok_or(Error::Budget("preparation width"))?;
	if !phase.is_finite() {
		return Err(Error::NonFinite);
	}
	if dimension > 1
		&& dimension
			.checked_mul(5)
			.and_then(|d| d.checked_sub(6))
			.is_none()
	{
		return Err(Error::Budget("preparation gate count"));
	}
	if adjoint {
		visitor(phase_gate(-phase, 0, 0))?;
	}
	for family in 0..2 {
		let is_z = if adjoint { family == 0 } else { family == 1 };
		for ordinal in 0..qubits {
			let depth = if adjoint {
				qubits - 1 - ordinal
			} else {
				ordinal
			};
			multiplexor(qubits, coefficient, depth, is_z, adjoint, visitor)?;
		}
	}
	if !adjoint {
		visitor(phase_gate(phase, 0, 0))?;
	}
	Ok(())
}
fn multiplexor(
	qubits: usize,
	coefficient: &mut dyn FnMut(usize, bool, usize) -> Result<f64>,
	depth: usize,
	is_z: bool,
	adjoint: bool,
	visitor: &mut dyn FnMut(ReplayGate) -> Result<()>,
) -> Result<()> {
	let count = 1usize << depth;
	let target = qubits - 1 - depth;
	for ordinal in 0..count {
		let index = if adjoint {
			count - 1 - ordinal
		} else {
			ordinal
		};
		let gray = index ^ (index >> 1);
		let angle = coefficient(depth, is_z, gray)?;
		if !angle.is_finite() {
			return Err(Error::NonFinite);
		}
		let cnot = || {
			let next = (index + 1) % count;
			let change = gray ^ (next ^ (next >> 1));
			let control =
				target + 1 + usize::try_from(change.trailing_zeros()).unwrap_or(usize::MAX);
			ReplayGate {
				kind: ReplayKind::X,
				target: Some(target),
				control_mask: 1usize << control,
				control_value: 1usize << control,
			}
		};
		if adjoint && count > 1 {
			visitor(cnot())?;
		}
		let angle = if adjoint { -angle } else { angle };
		if is_z {
			let base = phase_gate(-0.5 * angle, 0, 0);
			let conditional = phase_gate(angle, 1usize << target, 1usize << target);
			if adjoint {
				visitor(conditional)?;
				visitor(base)?;
			} else {
				visitor(base)?;
				visitor(conditional)?;
			}
		} else {
			visitor(ReplayGate {
				kind: ReplayKind::Ry(angle),
				target: Some(target),
				control_mask: 0,
				control_value: 0,
			})?;
		}
		if !adjoint && count > 1 {
			visitor(cnot())?;
		}
	}
	Ok(())
}
const fn phase_gate(angle: f64, mask: usize, value: usize) -> ReplayGate {
	ReplayGate {
		kind: ReplayKind::Phase(angle),
		target: None,
		control_mask: mask,
		control_value: value,
	}
}

/// Map a logical preparation primitive and attach signed outer controls.
///
/// The source must already have admitted its primitive sequence. This checks
/// the operand map and local mask shape, including for scalar phases.
/// # Errors
/// Rejects overlapping maps, out-of-width logical controls, invalid control
/// values and unrepresentable bits; propagates missing logical target errors.
pub fn map_preparation_gate(
	gate: ReplayGate,
	targets: &[usize],
	mask: usize,
	value: usize,
) -> Result<ReplayGate> {
	crate::replay::validate_mapping(targets.len(), targets, mask, value)?;
	let allowed = 1usize
		.checked_shl(
			u32::try_from(targets.len()).map_err(|_| Error::Budget("preparation map width"))?,
		)
		.and_then(|n| n.checked_sub(1))
		.ok_or(Error::Budget("preparation map width"))?;
	if gate.control_mask & !allowed != 0 || gate.control_value & !gate.control_mask != 0 {
		return Err(Error::Encoding("preparation logical control shape"));
	}
	if let Some(t) = gate.target {
		let bit = 1usize
			.checked_shl(u32::try_from(t).map_err(|_| Error::Budget("preparation target"))?)
			.ok_or(Error::Budget("preparation target"))?;
		if gate.control_mask & bit != 0 {
			return Err(Error::Encoding("preparation target/control overlap"));
		}
	}
	gate.mapped(targets, mask, value)
}
