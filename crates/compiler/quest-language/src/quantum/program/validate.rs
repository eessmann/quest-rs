//! Semantic and bound operation validation invariants.
use super::QuantumRegionBuilder;
use crate::{
	angle::Angle,
	quantum::{Error, Gate, Operation, Result, model::SemanticOperation},
};

impl QuantumRegionBuilder {
	pub(super) fn validate_operation(
		&self,
		operation: &SemanticOperation,
		depth: usize,
	) -> Result<()> {
		if depth > 64 {
			return Err(Error::Budget("conditional nesting"));
		}
		match operation {
			SemanticOperation::Gate {
				gate,
				targets,
				controls,
			} => {
				self.gate_operation(gate.clone(), targets, controls)?;
			}
			SemanticOperation::GlobalPhase { angle, controls } => {
				self.check_angle(angle)?;
				self.operands(&[], controls)?;
			}
			SemanticOperation::Numerical {
				matrix,
				targets,
				controls,
			} => {
				self.operands(targets, controls)?;
				if matrix.num_qubits() != targets.len() {
					return Err(Error::MatrixDimension);
				}
			}
			SemanticOperation::Oracle {
				fragment,
				targets,
				controls,
			} => {
				self.operands(targets, controls)?;
				fragment.check_operands(targets, controls)?;
			}
			SemanticOperation::Measure { qubit, bit } => {
				self.check_qubit(*qubit)?;
				self.check_bit(*bit)?;
			}
			SemanticOperation::Reset { qubit } => self.check_qubit(*qubit)?,
			SemanticOperation::Barrier { qubits } => {
				self.operands(qubits, &[])?;
			}
			SemanticOperation::Channel { kraus, targets } => {
				self.operands(targets, &[])?;
				if kraus.is_empty()
					|| kraus
						.iter()
						.any(|matrix| matrix.num_qubits() != targets.len())
				{
					return Err(Error::MatrixDimension);
				}
			}
			SemanticOperation::Conditional { bit, operation, .. } => {
				self.check_bit(*bit)?;
				self.validate_operation(operation, depth.saturating_add(1))?;
			}
		}
		Ok(())
	}

	pub(super) fn validate_bound_operation(
		&self,
		operation: &Operation,
		depth: usize,
	) -> Result<()> {
		if depth > 64 {
			return Err(Error::Budget("conditional nesting"));
		}
		let semantic = match operation {
			Operation::Gate {
				gate,
				targets,
				controls,
			} => SemanticOperation::Gate {
				gate: Gate::from_bound(gate)?,
				targets: targets.clone(),
				controls: controls.clone(),
			},
			Operation::GlobalPhase { radians, controls } => SemanticOperation::GlobalPhase {
				angle: Angle::radians(*radians)?,
				controls: controls.clone(),
			},
			Operation::Numerical {
				matrix,
				targets,
				controls,
			} => SemanticOperation::Numerical {
				matrix: matrix.clone(),
				targets: targets.clone(),
				controls: controls.clone(),
			},
			Operation::Oracle {
				fragment,
				targets,
				controls,
			} => SemanticOperation::Oracle {
				fragment: fragment.clone(),
				targets: targets.clone(),
				controls: controls.clone(),
			},
			Operation::Channel { kraus, targets } => SemanticOperation::Channel {
				kraus: kraus.clone(),
				targets: targets.clone(),
			},
			Operation::Measure { qubit, bit } => SemanticOperation::Measure {
				qubit: *qubit,
				bit: *bit,
			},
			Operation::Reset { qubit } => SemanticOperation::Reset { qubit: *qubit },
			Operation::Barrier { qubits } => SemanticOperation::Barrier {
				qubits: qubits.clone(),
			},
			Operation::Conditional { bit, operation, .. } => {
				self.check_bit(*bit)?;
				return self.validate_bound_operation(operation, depth.saturating_add(1));
			}
		};
		self.validate_operation(&semantic, depth)
	}
}
