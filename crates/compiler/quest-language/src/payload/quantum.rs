//! Immutable numerical payloads with explicit effectful dispatch semantics.
use crate::{KrausChannel, NumericalOperator};
use std::sync::Arc;
#[derive(Debug, Clone)]
pub enum QuantumPayload {
	/// Ordered wires contain controls first, then matrix targets.
	Matrix {
		matrix: NumericalOperator,
		control_states: Arc<[bool]>,
	},
	/// Ordered wires contain the Kraus targets. This operation needs a density matrix.
	///
	/// ```compile_fail
	/// use quest_language::{NumericalOperator, QuantumPayload};
	/// fn unchecked(operators: Vec<NumericalOperator>) -> QuantumPayload {
	///     QuantumPayload::Channel(operators.into())
	/// }
	/// ```
	Channel(KrausChannel),
}
impl QuantumPayload {
	#[must_use]
	pub fn num_wires(&self) -> usize {
		match self {
			Self::Matrix {
				matrix,
				control_states,
			} => matrix.num_qubits().saturating_add(control_states.len()),
			Self::Channel(channel) => channel.num_qubits(),
		}
	}
	#[must_use]
	pub const fn requires_density_matrix(&self) -> bool {
		matches!(self, Self::Channel(_))
	}
	/// Include each operator handle and each distinct padded matrix allocation.
	#[must_use]
	pub fn retained_bytes(&self) -> Option<usize> {
		self.retained_bytes_with(&mut crate::quantum::RetainedStorage::default())
	}

	/// Count this payload together with the other live payloads in the walk.
	pub fn retained_bytes_with(
		&self,
		storage: &mut crate::quantum::RetainedStorage,
	) -> Option<usize> {
		storage.payload(self).ok()
	}
}
