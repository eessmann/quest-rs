//! Reconstruct ideal source operations from bound snapshots and classify structured errors.
use crate::{
	Angle, BoundAngleTarget, BoundGate, BoundRegion, CompilerError, DependencyKind, Error, Gate,
	Instruction, Operation, QuantumRegion, RBig, Result, StructuredTerminalError,
};
use quest_language::quantum::model::{Occurrence, SemanticOperation};
use std::collections::BTreeMap;
use std::sync::Arc;

fn source_angle(target: Option<&BoundAngleTarget>, radians: f64) -> Result<Angle> {
	let angle = match target {
		Some(BoundAngleTarget::RationalPi { denominator, .. }) if denominator.is_zero() => {
			return Err(Error::ZeroDenominator);
		}
		Some(BoundAngleTarget::AffinePi {
			radians_denominator,
			pi_denominator,
			..
		}) if radians_denominator.is_zero() || pi_denominator.is_zero() => {
			return Err(Error::ZeroDenominator);
		}
		Some(BoundAngleTarget::DyadicRadians { bits }) => Angle::radians(f64::from_bits(*bits)),
		Some(BoundAngleTarget::RationalPi {
			numerator,
			denominator,
		}) => Angle::rational_pi(RBig::from_parts_signed(
			numerator.clone(),
			denominator.clone(),
		)),
		Some(BoundAngleTarget::AffinePi {
			radians_numerator,
			radians_denominator,
			pi_numerator,
			pi_denominator,
		}) => Angle::affine(
			RBig::from_parts_signed(radians_numerator.clone(), radians_denominator.clone()),
			RBig::from_parts_signed(pi_numerator.clone(), pi_denominator.clone()),
		),
		None => Angle::radians(radians),
	}?;
	// A compiled replacement can keep a previous instruction's target.
	// Only reconstruct a symbolic source when it binds to the actual bits.
	let (value, _) = angle.evaluate_target(&BTreeMap::new())?;
	if value.to_bits() != radians.to_bits() {
		return Err(Error::InvalidId);
	}
	Ok(angle)
}

fn source_gate(gate: &BoundGate, targets: &[Option<BoundAngleTarget>]) -> Result<Gate> {
	let at = |index| targets.get(index).and_then(Option::as_ref);
	Ok(match gate {
		BoundGate::Rx(value) => Gate::Rx(source_angle(at(0), *value)?),
		BoundGate::Ry(value) => Gate::Ry(source_angle(at(0), *value)?),
		BoundGate::Rz(value) => Gate::Rz(source_angle(at(0), *value)?),
		BoundGate::Phase(value) => Gate::Phase(source_angle(at(0), *value)?),
		BoundGate::U { theta, phi, lambda } => Gate::U {
			theta: source_angle(at(0), *theta)?,
			phi: source_angle(at(1), *phi)?,
			lambda: source_angle(at(2), *lambda)?,
		},
		_ => Gate::from_bound(gate)?,
	})
}

fn source_operation(instruction: &Instruction) -> Result<Option<SemanticOperation>> {
	let targets = instruction.angle_targets();
	Ok(Some(match instruction.operation() {
		Operation::Gate {
			gate,
			targets: wires,
			controls,
		} => SemanticOperation::Gate {
			gate: source_gate(gate, targets)?,
			targets: Arc::clone(wires),
			controls: Arc::clone(controls),
		},
		Operation::GlobalPhase { radians, controls } => SemanticOperation::GlobalPhase {
			angle: source_angle(targets.first().and_then(Option::as_ref), *radians)?,
			controls: Arc::clone(controls),
		},
		Operation::Numerical {
			matrix,
			targets,
			controls,
		} => SemanticOperation::Numerical {
			matrix: matrix.clone(),
			targets: Arc::clone(targets),
			controls: Arc::clone(controls),
		},
		Operation::Oracle {
			fragment,
			targets,
			controls,
		} => SemanticOperation::Oracle {
			fragment: fragment.clone(),
			targets: Arc::clone(targets),
			controls: Arc::clone(controls),
		},
		Operation::Measure { qubit, bit } => SemanticOperation::Measure {
			qubit: *qubit,
			bit: *bit,
		},
		Operation::Reset { qubit } => SemanticOperation::Reset { qubit: *qubit },
		Operation::Barrier { qubits } => SemanticOperation::Barrier {
			qubits: Arc::clone(qubits),
		},
		Operation::Channel { channel, targets } => SemanticOperation::Channel {
			channel: channel.clone(),
			targets: Arc::clone(targets),
		},
		Operation::Conditional { .. } => return Ok(None),
	}))
}

pub fn bound_as_ideal(bound: &BoundRegion) -> Result<Option<QuantumRegion>> {
	let Some(owner) = bound.instructions().iter().find_map(|instruction| {
		let operands = instruction.operation().operands();
		operands
			.targets()
			.first()
			.map(|q| q.owner())
			.or_else(|| operands.controls().first().map(|c| c.qubit().owner()))
	}) else {
		return Ok(None);
	};
	let mut occurrences = Vec::new();
	occurrences
		.try_reserve_exact(bound.instructions().len())
		.map_err(|_| Error::Budget("beam bound adapter storage"))?;
	for instruction in bound.instructions() {
		let operation = match source_operation(instruction) {
			Ok(Some(operation)) => operation,
			Ok(None) | Err(Error::InvalidId | Error::ZeroDenominator | Error::NonFinite) => {
				return Ok(None);
			}
			Err(error) => return Err(error),
		};
		occurrences.push(Occurrence {
			id: instruction.id(),
			provenance: instruction.provenance(),
			source: instruction.source().cloned(),
			operation,
		});
	}
	let explicit = bound
		.dependencies()
		.iter()
		.filter(|edge| edge.kind == DependencyKind::Explicit)
		.map(|edge| (edge.before, edge.after))
		.collect();
	let ideal = QuantumRegion::from_parts(
		owner,
		bound.num_qubits(),
		bound.num_bits(),
		// Bound expressions have already become constants. Preserve every
		// original parameter slot, including unused ones, in owner order.
		bound
			.binding_storage()
			.keys()
			.map(|id| format!("p{}", id.index()))
			.collect(),
		occurrences,
		explicit,
		bound.limits(),
		Arc::clone(bound.provenance_arc()),
	)?;
	if ideal.dependencies() != bound.dependencies() {
		return Ok(None);
	}
	Ok(Some(ideal))
}

pub fn structured_error(error: StructuredTerminalError) -> CompilerError {
	match error {
		StructuredTerminalError::Circuit(error) => error.into(),
		error => CompilerError::Structured(error),
	}
}

#[cfg(test)]
mod structured_error_tests {
	use super::*;
	use googletest::prelude::*;

	#[gtest]
	fn structured_language_error_keeps_its_specific_cause() {
		let error = structured_error(StructuredTerminalError::Language(
			crate::LanguageError::Budget("source diagnostic"),
		));
		expect_true!(matches!(
			error,
			CompilerError::Structured(inner)
				if matches!(Some(&inner), Some(StructuredTerminalError::Language(
					crate::LanguageError::Budget("source diagnostic")
				)))
		));
	}
}
