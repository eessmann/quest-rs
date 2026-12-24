//! Replay primitives shared by every gate stream; one primitive is live at a time.
use crate::matching::{admit, bit};
use crate::{Error, NumericalPolicy, OracleFragment, Result};
use quest_compile::{Angle, Control, ControlState, Gate, QuantumRegionBuilder};
/// Replay primitive family. Phase means a conditional scalar phase.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ReplayKind {
	/// Hadamard on one target.
	H,
	/// X on one target.
	X,
	/// Real flag rotation in radians.
	Ry(f64),
	/// Scalar e^(i angle) on the selected subspace.
	Phase(f64),
}
/// A bounded primitive with signed computational controls.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ReplayGate {
	/// Primitive family and optional angle.
	pub kind: ReplayKind,
	/// Target bit, absent only for scalar phases.
	pub target: Option<usize>,
	/// Bits tested by the control predicate.
	pub control_mask: usize,
	/// Required values on the control mask.
	pub control_value: usize,
}
impl ReplayGate {
	pub(crate) fn mapped(
		self,
		targets: &[usize],
		outer_mask: usize,
		outer_value: usize,
	) -> Result<Self> {
		let map = |value: usize| -> Result<usize> {
			let mut mapped = 0_usize;
			for (local, &physical) in targets.iter().enumerate() {
				if value & bit(local)? != 0 {
					mapped |= bit(physical)?;
				}
			}
			Ok(mapped)
		};
		Ok(Self {
			kind: self.kind,
			target: self
				.target
				.map(|t| {
					targets
						.get(t)
						.copied()
						.ok_or(Error::Encoding("matching mapped target"))
				})
				.transpose()?,
			control_mask: map(self.control_mask)? | outer_mask,
			control_value: map(self.control_value)? | outer_value,
		})
	}
}
pub fn oracle_from_replay(
	num_qubits: usize,
	gate_count: usize,
	retained_bytes: usize,
	policy: NumericalPolicy,
	visit: impl FnOnce(&mut dyn FnMut(ReplayGate) -> Result<()>) -> Result<()>,
) -> Result<OracleFragment> {
	// Includes semantic and bound instruction copies, operands and angle payloads.
	let per_gate = num_qubits
		.checked_mul(128)
		.and_then(|b| b.checked_add(2048))
		.ok_or(Error::Budget("matching circuit size"))?;
	let bytes = gate_count
		.checked_mul(per_gate)
		.and_then(|b| b.checked_add(retained_bytes))
		.ok_or(Error::Budget("matching circuit size"))?;
	admit(bytes, policy)?;
	let mut builder = QuantumRegionBuilder::new(num_qubits, 0)?;
	visit(&mut |primitive| {
		let mut controls = crate::matching::reserve(
			usize::try_from(primitive.control_mask.count_ones())
				.map_err(|_| Error::Budget("matching controls"))?,
		)?;
		for index in 0..num_qubits {
			let mask = bit(index)?;
			if primitive.control_mask & mask != 0 {
				controls.push(Control::new(
					builder.qubit(index)?,
					if primitive.control_value & mask != 0 {
						ControlState::One
					} else {
						ControlState::Zero
					},
				));
			}
		}
		if let ReplayKind::Phase(angle) = primitive.kind {
			builder.global_phase(Angle::radians(angle)?, &controls)?;
		} else {
			let target = builder.qubit(
				primitive
					.target
					.ok_or(Error::Encoding("matching gate target"))?,
			)?;
			let gate = match primitive.kind {
				ReplayKind::H => Gate::H,
				ReplayKind::X => Gate::X,
				ReplayKind::Ry(angle) => Gate::Ry(Angle::radians(angle)?),
				ReplayKind::Phase(_) => return Err(Error::Encoding("matching scalar phase")),
			};
			builder.gate(gate, &[target], &controls)?;
		}
		Ok(())
	})?;
	Ok(OracleFragment::builder(builder.finish()?.bind(&[])?)
		.matrix_tolerance(1e-12)?
		.matrix_policy(policy.matrix_policy())
		.build()?)
}
