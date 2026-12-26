//! Semantic and bound operation validation invariants.
use super::{ProgramLimits, QuantumRegionBuilder};
use crate::{
	angle::Angle,
	quantum::{Error, Gate, Operation, Result, model::SemanticOperation, storage::StorageUsage},
};

impl QuantumRegionBuilder {
	/// Check a fresh oracle body without reconstructing a region graph.
	/// The first wire establishes the local owner for all remaining operands.
	pub(in crate::quantum) fn oracle_storage(
		qubits: usize,
		operations: &[Operation],
		limits: ProgramLimits,
	) -> Result<StorageUsage> {
		if operations.len() > limits.max_operations {
			return Err(Error::Budget("operation count"));
		}
		let mut validator = Self::with_limits(qubits, 0, limits)?;
		let mut owner_known = false;
		let mut staged = validator.storage.stage();
		let mut bytes = size_of_val(operations);
		for operation in operations {
			if !matches!(
				operation,
				Operation::Gate { .. }
					| Operation::GlobalPhase { .. }
					| Operation::Barrier { .. }
					| Operation::Numerical { .. }
					| Operation::Oracle { .. }
			) {
				return Err(Error::NotUnitary);
			}
			if !owner_known && let Some(q) = operation.qubits().next() {
				validator.owner = q.owner();
				owner_known = true;
			}
			validator.validate_bound_operation(operation, 0)?;
			let operands = operation.operand_storage_bytes()?;
			let payload = staged.operation(operation)?;
			bytes = bytes
				.checked_add(operands)
				.and_then(|n| n.checked_add(payload))
				.ok_or(Error::Budget("oracle storage"))?;
		}
		let storage = staged.admit(limits.max_matrix_bytes)?;
		let metadata = bytes
			.checked_sub(storage.matrix_bytes)
			.ok_or(Error::Budget("oracle storage"))?;
		if !limits.fits_metadata(metadata) {
			return Err(Error::Budget("oracle storage"));
		}
		Ok(storage)
	}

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
