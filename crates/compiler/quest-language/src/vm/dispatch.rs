use super::{GateRequest, OwnedGate};
use std::collections::TryReserveError;
impl GateRequest<'_> {
	/// Resolve the numerical action, including the requested inverse. Intrinsic
	/// controls are already present in the request's signed controls.
	/// # Errors
	/// Rejects missing, extra or nonfinite gate parameters.
	pub fn action(self) -> crate::quantum::Result<crate::quantum::GateAction> {
		let action = crate::quantum::GateAction::from_kind(self.gate, self.parameters)?;
		Ok(if self.inverse {
			action.adjoint()
		} else {
			action
		})
	}
}

impl OwnedGate {
	// Only a nested call buffer needs a private copy. Its modifiers can
	// reverse the sequence, invert the gate or attach additional controls.
	pub(super) fn copy_for_buffer(&self) -> Result<Self, TryReserveError> {
		fn copy<T: Copy>(source: &[T]) -> Result<Vec<T>, TryReserveError> {
			let mut result = Vec::new();
			result.try_reserve_exact(source.len())?;
			result.extend_from_slice(source);
			Ok(result)
		}
		Ok(Self {
			kind: self.kind,
			parameters: copy(&self.parameters)?,
			targets: copy(&self.targets)?,
			controls: copy(&self.controls)?,
			inverse: self.inverse,
		})
	}
}
