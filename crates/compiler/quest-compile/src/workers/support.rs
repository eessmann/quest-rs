//! Private shared candidate binding, provenance, and replacement helpers.
use super::WorkerError;
use crate::{
	Angle, BoundAngleTarget, Control, ControlState, Error, Gate, OccurrenceId, ProvenanceGraph,
	ProvenanceId, QuantumRegion, QubitId,
};
use dashu_base::BitTest;
use quest_language::quantum::model::{Occurrence, SemanticOperation};
use quest_math::{AngleTarget, Axis, Limits, Sequence, Target};
use std::sync::Arc;

/// # Errors
/// Rejects invalid semantic candidates, incompatible interfaces, and configured resource limits.
#[expect(
	clippy::redundant_pub_crate,
	reason = "Shared only with sibling structured synthesis adapter"
)]
pub(crate) fn target_angle(angle: &Angle, limits: Limits) -> Result<AngleTarget, WorkerError> {
	let (_, target) = angle.evaluate_target(&std::collections::BTreeMap::new())?;
	let cap = usize::try_from(limits.coefficient_bits.min(16_384))
		.map_err(|_| WorkerError::Budget("angle identity bits"))?;
	let check = |values: &[&dashu_int::IBig]| {
		if values.iter().any(|value| value.bit_len() > cap) {
			Err(WorkerError::Budget("angle identity bits"))
		} else {
			Ok(())
		}
	};
	Ok(match target {
		BoundAngleTarget::DyadicRadians { bits } => AngleTarget::DyadicRadians { bits },
		BoundAngleTarget::RationalPi {
			numerator,
			denominator,
		} => {
			check(&[&numerator, &denominator])?;
			AngleTarget::RationalPi {
				numerator,
				denominator,
			}
		}
		BoundAngleTarget::AffinePi {
			radians_numerator,
			radians_denominator,
			pi_numerator,
			pi_denominator,
		} => {
			check(&[
				&radians_numerator,
				&radians_denominator,
				&pi_numerator,
				&pi_denominator,
			])?;
			AngleTarget::AffinePi {
				radians_numerator,
				radians_denominator,
				pi_numerator,
				pi_denominator,
			}
		}
	})
}
/// # Errors
/// Rejects invalid semantic candidates, incompatible interfaces, and configured resource limits.
#[expect(
	clippy::redundant_pub_crate,
	reason = "Shared only with sibling beam approximate adapter"
)]
pub(crate) fn rotation(
	operation: &SemanticOperation,
	limits: Limits,
) -> Result<Option<Target>, WorkerError> {
	if let SemanticOperation::Gate { gate, .. } = operation {
		let (axis, angle) = match gate {
			Gate::Rx(angle) => (Axis::X, angle),
			Gate::Ry(angle) => (Axis::Y, angle),
			Gate::Rz(angle) => (Axis::Z, angle),
			_ => return Ok(None),
		};
		return Ok(Some(Target {
			axis,
			angle: target_angle(angle, limits)?,
		}));
	}
	Ok(None)
}
pub(super) fn positional_controls(
	controls: &[Control],
) -> Result<Vec<quest_math::Control>, WorkerError> {
	controls
		.iter()
		.enumerate()
		.map(|(index, control)| {
			Ok(quest_math::Control {
				qubit: index
					.checked_add(1)
					.ok_or(WorkerError::Budget("control index"))?,
				positive: control.state() == ControlState::One,
			})
		})
		.collect()
}
/// # Errors
/// Rejects invalid semantic candidates, incompatible interfaces, and configured resource limits.
#[expect(
	clippy::redundant_pub_crate,
	reason = "Shared only with sibling beam adapters"
)]
pub(crate) fn admit_output(count: usize, extra: usize, maximum: usize) -> Result<(), WorkerError> {
	if count
		.checked_add(extra)
		.is_none_or(|count| count > maximum.min(16_384))
	{
		return Err(WorkerError::Budget("output operations"));
	}
	Ok(())
}
fn semantic(
	operation: &quest_math::Operation,
	wires: &[QubitId],
) -> Result<SemanticOperation, WorkerError> {
	let mut controls = operation
		.controls
		.iter()
		.map(|control| {
			Ok(Control::new(
				*wires.get(control.qubit).ok_or(Error::InvalidId)?,
				if control.positive {
					ControlState::One
				} else {
					ControlState::Zero
				},
			))
		})
		.collect::<crate::Result<Vec<_>>>()?;
	let mut targets = operation
		.targets
		.iter()
		.map(|target| wires.get(*target).copied().ok_or(Error::InvalidId))
		.collect::<crate::Result<Vec<_>>>()?;
	let gate = match operation.gate {
		quest_math::Gate::H => Gate::H,
		quest_math::Gate::X => Gate::X,
		quest_math::Gate::Y => Gate::Y,
		quest_math::Gate::Z => Gate::Z,
		quest_math::Gate::S => Gate::S,
		quest_math::Gate::Sdg => Gate::Sdg,
		quest_math::Gate::T => Gate::T,
		quest_math::Gate::Tdg => Gate::Tdg,
		quest_math::Gate::Swap => Gate::Swap,
		quest_math::Gate::W => {
			return Ok(SemanticOperation::GlobalPhase {
				angle: Angle::pi(1, 4)?,
				controls: controls.into(),
			});
		}
		quest_math::Gate::Cx | quest_math::Gate::Cz => {
			let control = targets.first().copied().ok_or(Error::InvalidId)?;
			targets.remove(0);
			controls.push(Control::new(control, ControlState::One));
			if operation.gate == quest_math::Gate::Cx {
				Gate::X
			} else {
				Gate::Z
			}
		}
	};
	Ok(SemanticOperation::Gate {
		gate,
		targets: targets.into(),
		controls: controls.into(),
	})
}
#[expect(
	clippy::redundant_pub_crate,
	reason = "Shared only with sibling beam adapters"
)]
pub(crate) struct ProvenanceBudget {
	pub(super) remaining: usize,
}
impl ProvenanceBudget {
	pub(crate) const fn new(limits: Limits) -> Self {
		Self {
			remaining: if limits.bytes < 64 * 1024 * 1024 {
				limits.bytes
			} else {
				64 * 1024 * 1024
			},
		}
	}
	pub(super) fn charge(&mut self, count: usize) -> Result<(), WorkerError> {
		let bytes = count
			.checked_mul(size_of::<ProvenanceId>())
			.ok_or(WorkerError::Budget("aggregate provenance bytes"))?;
		self.remaining = self
			.remaining
			.checked_sub(bytes)
			.ok_or(WorkerError::Budget("aggregate provenance bytes"))?;
		Ok(())
	}
	pub(crate) fn edit(&mut self, program: &QuantumRegion) -> Result<ProvenanceGraph, WorkerError> {
		self.remaining = self.remaining.min(program.limits().max_provenance_bytes);
		Ok(ProvenanceGraph::edit(
			Arc::clone(program.provenance_arc()),
			self.remaining,
		)?)
	}
	pub(crate) fn finish(
		self,
		mut graph: ProvenanceGraph,
		next: usize,
	) -> Result<Arc<ProvenanceGraph>, WorkerError> {
		if graph.retained_bytes()? > self.remaining {
			return Err(WorkerError::Budget("aggregate provenance bytes"));
		}
		graph.retain_next_occurrence(next);
		Ok(Arc::new(graph))
	}
	pub(crate) fn copy(&mut self, inputs: &[Occurrence]) -> Result<Vec<ProvenanceId>, WorkerError> {
		let count = inputs.len();
		self.charge(count)?;
		let mut ids = Vec::new();
		ids.try_reserve_exact(count)
			.map_err(|_| WorkerError::Budget("provenance allocation"))?;
		ids.extend(inputs.iter().map(|o| o.provenance));
		Ok(ids)
	}
}
pub(super) fn replacement(
	sequence: &Sequence,
	interface: &[QubitId],
	inputs: &[Occurrence],
	next: &mut usize,
	budget: &mut ProvenanceBudget,
	graph: &mut ProvenanceGraph,
) -> Result<(Vec<Occurrence>, ProvenanceId), WorkerError> {
	let first = inputs.first().ok_or(Error::InvalidId)?;
	budget.charge(sequence.operations.len())?;
	budget.charge(1)?; // Report root, including a rewrite with no surviving output.
	let inputs = budget.copy(inputs)?;
	let provenance = graph.rewrite(&inputs, budget.remaining)?;
	let mut output = Vec::new();
	output
		.try_reserve_exact(sequence.operations.len())
		.map_err(|_| WorkerError::Budget("replacement allocation"))?;
	for (index, operation) in sequence.operations.iter().enumerate() {
		let id = if index == 0 {
			first.id
		} else {
			let id = OccurrenceId {
				owner: first.id.owner,
				index: *next,
			};
			*next = next
				.checked_add(1)
				.ok_or(WorkerError::Budget("occurrence identities"))?;
			id
		};
		output.push(Occurrence {
			id,
			provenance,
			source: first.source.clone(),
			operation: semantic(operation, interface)?,
		});
	}
	Ok((output, provenance))
}
/// # Errors
/// Rejects invalid semantic candidates, incompatible interfaces, and configured resource limits.
#[cfg(feature = "workers")]
#[expect(
	clippy::redundant_pub_crate,
	reason = "Shared only with sibling beam adapters"
)]
pub(crate) fn candidate_replacement(
	sequence: &Sequence,
	interface: &[QubitId],
	inputs: &[Occurrence],
	next: &mut usize,
	budget: &mut ProvenanceBudget,
	graph: &mut ProvenanceGraph,
) -> Result<(Vec<Occurrence>, ProvenanceId), WorkerError> {
	let first = inputs.first().ok_or(Error::InvalidId)?;
	budget.charge(
		sequence
			.operations
			.len()
			.checked_add(1)
			.ok_or(WorkerError::Budget("candidate report root"))?,
	)?;
	let ids = budget.copy(inputs)?;
	let provenance = graph.rewrite(&ids, budget.remaining)?;
	let mut output = Vec::new();
	output
		.try_reserve_exact(sequence.operations.len())
		.map_err(|_| WorkerError::Budget("candidate allocation"))?;
	for operation in &sequence.operations {
		let id = OccurrenceId {
			owner: first.id.owner,
			index: *next,
		};
		*next = next
			.checked_add(1)
			.ok_or(WorkerError::Budget("candidate occurrence identities"))?;
		output.push(Occurrence {
			id,
			provenance,
			source: first.source.clone(),
			operation: semantic(operation, interface)?,
		});
	}
	Ok((output, provenance))
}
