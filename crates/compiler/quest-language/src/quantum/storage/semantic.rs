use super::{RetainedStorage, StagedStorage};
use crate::{
	matrix::NumericalOperator,
	quantum::{Control, Error, QubitId, Result, SemanticOperation},
};

impl SemanticOperation {
	/// # Errors
	/// Rejects storage arithmetic overflow.
	pub fn retained_bytes(&self) -> Result<usize> {
		RetainedStorage::default().measure(|walk| self.measure(walk))
	}

	pub(in crate::quantum) fn measure(&self, storage: &mut StagedStorage<'_>) -> Result<usize> {
		storage.visit()?;
		let operands = self.operands();
		let array = |count: usize, element: usize| {
			count
				.checked_mul(element)
				.and_then(|bytes| bytes.checked_add(const { 3 * size_of::<usize>() }))
				.ok_or(Error::Budget("ideal operand storage"))
		};
		let bytes = array(operands.targets().len(), size_of::<QubitId>())?
			.checked_add(array(operands.controls().len(), size_of::<Control>())?)
			.ok_or(Error::Budget("ideal operand storage"))?;
		let extra = match self {
			Self::Gate { gate, .. } => gate.angles().try_fold(0usize, |total, angle| {
				total
					.checked_add(angle.retained_bytes()?)
					.ok_or(Error::Budget("ideal angle storage"))
			})?,
			Self::GlobalPhase { angle, .. } => angle.retained_bytes()?,
			Self::Numerical { matrix, .. } => storage.matrix(matrix)?,
			Self::Oracle { fragment, .. } => storage.oracle(fragment)?,
			Self::Channel { channel, .. } => {
				array(channel.operators().len(), size_of::<NumericalOperator>())?
					.checked_add(storage.channel(channel)?)
					.ok_or(Error::Budget("ideal channel storage"))?
			}
			Self::Conditional { operation, .. } => {
				// The boxed body owns the operand arrays.
				return size_of::<Self>()
					.checked_add(operation.measure(storage)?)
					.ok_or(Error::Budget("ideal conditional storage"));
			}
			Self::Measure { .. } | Self::Reset { .. } | Self::Barrier { .. } => 0,
		};
		bytes
			.checked_add(extra)
			.ok_or(Error::Budget("ideal storage"))
	}
}
