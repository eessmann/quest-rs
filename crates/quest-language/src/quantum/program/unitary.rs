//! Exact unitary circuit wrapper supporting adjoint and coherent control lifting.
use super::QuantumRegion;
use crate::quantum::{Control, Error, Result, model::SemanticOperation};
use std::collections::BTreeSet;

#[derive(Debug, Clone)]
pub struct UnitaryCircuit(pub(super) QuantumRegion);
impl UnitaryCircuit {
	#[must_use]
	pub fn into_program(self) -> QuantumRegion {
		self.0
	}
	#[must_use]
	pub const fn program(&self) -> &QuantumRegion {
		&self.0
	}
	/// # Errors
	/// Rejects invalid retained identifiers or cyclic dependencies when rebuilding the adjoint.
	pub fn adjoint(self) -> Result<Self> {
		let mut p = self.0;
		p.occurrences.reverse();
		// Adjoint is a new composition: occurrence identities/provenance remain
		// stable, while their scheduling order follows the reversed circuit.
		for o in &mut p.occurrences {
			match &mut o.operation {
				SemanticOperation::Gate { gate, .. } => *gate = gate.adjoint()?,
				SemanticOperation::GlobalPhase { angle, .. } => *angle = angle.negated()?,
				SemanticOperation::Barrier { .. } => {}
				_ => return Err(Error::NotUnitary),
			}
		}
		// Quantum hazards are rebuilt in reverse composition order; reversing
		// explicit edges retains their semantics without serializing disjoint
		// operations that had no dependency in the original circuit.
		p.explicit_edges = p.explicit_edges.into_iter().map(|(a, b)| (b, a)).collect();
		Ok(Self(QuantumRegion::from_parts(
			p.owner,
			p.num_qubits,
			p.num_bits,
			p.parameters,
			p.occurrences,
			p.explicit_edges,
			p.limits,
			p.provenance,
		)?))
	}
	/// Coherently controls the complete circuit, including its global phase.
	/// Control qubits must belong to this program and be untouched by its body.
	/// # Errors
	/// Rejects invalid or overlapping controls, unsupported operations, and invalid rebuilt dependencies.
	pub fn controlled(self, controls: &[Control]) -> Result<Self> {
		let mut p = self.0;
		let mut unique = BTreeSet::new();
		for c in controls {
			if c.qubit().owner != p.owner || c.qubit().index >= p.num_qubits {
				return Err(Error::InvalidId);
			}
			if !unique.insert(c.qubit()) {
				return Err(Error::DuplicateOperand);
			}
		}
		for o in &mut p.occurrences {
			if !matches!(o.operation, SemanticOperation::Barrier { .. })
				&& o.operation.qubits().any(|q| unique.contains(&q))
			{
				return Err(Error::DuplicateOperand);
			}
			match &mut o.operation {
				SemanticOperation::Gate {
					controls: existing, ..
				}
				| SemanticOperation::GlobalPhase {
					controls: existing, ..
				} => {
					let mut combined = existing
						.iter()
						.copied()
						.chain(controls.iter().copied())
						.collect::<Vec<_>>();
					combined.sort();
					*existing = combined.into();
				}
				SemanticOperation::Barrier { qubits } => {
					let mut combined = qubits.to_vec();
					for c in controls {
						if !combined.contains(&c.qubit()) {
							combined.push(c.qubit());
						}
					}
					*qubits = combined.into();
				}
				_ => return Err(Error::NotUnitary),
			}
		}
		Ok(Self(QuantumRegion::from_parts(
			p.owner,
			p.num_qubits,
			p.num_bits,
			p.parameters,
			p.occurrences,
			p.explicit_edges,
			p.limits,
			p.provenance,
		)?))
	}
}
