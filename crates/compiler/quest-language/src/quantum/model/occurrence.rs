//! Source spans, ideal occurrences, bound instructions, and angle-target storage accounting.
use super::{OccurrenceId, Operation, SemanticOperation};
use crate::{
	angle::BoundAngleTarget,
	quantum::{Error, ProvenanceId, Result},
};
use dashu_base::BitTest;
use dashu_int::IBig;
use std::sync::Arc;

#[derive(Debug, Clone, PartialEq, Eq)]
/// A source identifier and half-open byte range into frontend-owned text.
///
/// Macro operations use the compiler's display filename (including any path
/// remapping) and the original operation-keyword span. No file contents or
/// expansion stack are stored. Rendering checks the supplied text's boundaries.
pub struct SourceSpan {
	source: Arc<str>,
	start: usize,
	end: usize,
}
impl SourceSpan {
	/// # Errors
	/// Rejects an end offset preceding the start offset.
	pub fn new(source: impl Into<Arc<str>>, start: usize, end: usize) -> Result<Self> {
		if end < start {
			return Err(Error::SourceRange);
		}
		Ok(Self {
			source: source.into(),
			start,
			end,
		})
	}
	pub(in crate::quantum) fn file_name(&self) -> Arc<str> {
		self.source.clone()
	}
	/// Source identifier; text is supplied by the frontend's source resolver.
	#[must_use]
	pub fn source(&self) -> &str {
		&self.source
	}
	#[must_use]
	pub const fn range(&self) -> std::ops::Range<usize> {
		self.start..self.end
	}
}

pub type Occurrence = StoredOccurrence<SemanticOperation>;

#[derive(Debug, Clone)]
pub struct StoredOccurrence<O> {
	pub id: OccurrenceId,
	pub provenance: ProvenanceId,
	pub source: Option<SourceSpan>,
	pub operation: O,
}

#[derive(Debug, Clone)]
pub struct Instruction {
	pub id: OccurrenceId,
	pub provenance: ProvenanceId,
	pub source: Option<SourceSpan>,
	pub operation: Operation,
	pub angle_targets: Arc<[Option<BoundAngleTarget>]>,
}
/// Instruction equality is exact. Angles compare by bits and immutable
/// matrix and oracle payloads must retain their allocation identities.
impl PartialEq for Instruction {
	fn eq(&self, other: &Self) -> bool {
		self.id == other.id
			&& self.provenance == other.provenance
			&& self.source == other.source
			&& self.angle_targets == other.angle_targets
			&& same_operation(&self.operation, &other.operation)
	}
}

// Binding clones immutable payload handles. Checking their identities avoids
// re-reading dense matrices or expanding a shared oracle body.
fn same_operation(a: &Operation, b: &Operation) -> bool {
	if a.operands().targets() != b.operands().targets()
		|| a.operands().controls() != b.operands().controls()
	{
		return false;
	}
	match (a, b) {
		(Operation::Gate { gate: x, .. }, Operation::Gate { gate: y, .. }) => {
			x.kind() == y.kind()
				&& x.parameters()
					.map(f64::to_bits)
					.eq(y.parameters().map(f64::to_bits))
		}
		(Operation::GlobalPhase { radians: x, .. }, Operation::GlobalPhase { radians: y, .. }) => {
			x.to_bits() == y.to_bits()
		}
		(Operation::Numerical { matrix: x, .. }, Operation::Numerical { matrix: y, .. }) => {
			x.storage() == y.storage() && x.evidence_identity() == y.evidence_identity()
		}
		(Operation::Oracle { fragment: x, .. }, Operation::Oracle { fragment: y, .. }) => {
			x.shares_storage_with(y) && x.is_adjoint() == y.is_adjoint()
		}
		(Operation::Measure { bit: x, .. }, Operation::Measure { bit: y, .. }) => x == y,
		(Operation::Reset { .. }, Operation::Reset { .. })
		| (Operation::Barrier { .. }, Operation::Barrier { .. }) => true,
		(Operation::Channel { channel: x, .. }, Operation::Channel { channel: y, .. }) => {
			x.shares_storage_with(y)
		}
		(
			Operation::Conditional {
				bit: left_bit,
				expected: left_value,
				operation: left_body,
			},
			Operation::Conditional {
				bit: right_bit,
				expected: right_value,
				operation: right_body,
			},
		) => {
			left_bit == right_bit
				&& left_value == right_value
				&& same_operation(left_body, right_body)
		}
		_ => false,
	}
}

impl Instruction {
	#[must_use]
	pub const fn id(&self) -> OccurrenceId {
		self.id
	}
	#[must_use]
	pub const fn provenance(&self) -> ProvenanceId {
		self.provenance
	}
	#[must_use]
	pub const fn source(&self) -> Option<&SourceSpan> {
		self.source.as_ref()
	}
	#[must_use]
	pub const fn operation(&self) -> &Operation {
		&self.operation
	}
	/// Exact source target identities for this instruction's angle parameters.
	#[must_use]
	pub fn angle_targets(&self) -> &[Option<BoundAngleTarget>] {
		&self.angle_targets
	}
	/// Conservative retained storage for exact angle-target sidecars.
	/// # Errors
	/// Rejects size arithmetic overflow.
	pub fn angle_target_storage_bytes(&self) -> Result<usize> {
		let mut bytes = self
			.angle_targets
			.len()
			.checked_mul(std::mem::size_of::<Option<BoundAngleTarget>>())
			.and_then(|x| x.checked_add(const { 3 * std::mem::size_of::<usize>() }))
			.ok_or(Error::Budget("angle target storage"))?;
		for target in self.angle_targets.iter().flatten() {
			bytes = bytes
				.checked_add(target.coefficient_bytes()?)
				.ok_or(Error::Budget("angle target storage"))?;
		}
		Ok(bytes)
	}
}
impl BoundAngleTarget {
	pub(crate) fn coefficient_bytes(&self) -> Result<usize> {
		fn coefficient(value: &IBig) -> Result<usize> {
			let limbs = u64::try_from(value.bit_len())
				.unwrap_or(u64::MAX)
				.div_ceil(64);
			let bytes = usize::try_from(limbs)
				.map_err(|_| Error::Budget("angle target storage"))?
				.checked_mul(8)
				.and_then(|x| x.checked_mul(2))
				.and_then(|x| x.checked_add(const { 3 * std::mem::size_of::<usize>() }))
				.ok_or(Error::Budget("angle target storage"))?;
			Ok(bytes)
		}
		let mut bytes = 0usize;
		let coefficients: &[&IBig] = match self {
			Self::DyadicRadians { .. } => &[],
			Self::RationalPi {
				numerator,
				denominator,
			} => &[numerator, denominator],
			Self::AffinePi {
				radians_numerator,
				radians_denominator,
				pi_numerator,
				pi_denominator,
			} => &[
				radians_numerator,
				radians_denominator,
				pi_numerator,
				pi_denominator,
			],
		};
		for value in coefficients {
			bytes = bytes
				.checked_add(coefficient(value)?)
				.ok_or(Error::Budget("angle target storage"))?;
		}
		Ok(bytes)
	}
}

#[cfg(test)]
mod rational_pi_binding_tests {
	use crate::{angle::Angle, rational::RBig};
	use dashu_int::IBig;
	use googletest::prelude::*;
	#[gtest]
	fn rational_pi_binding_rounds_only_after_multiplying_by_pi() -> googletest::Result<()> {
		let tiny =
			RBig::from_parts_signed(IBig::from(1), std::ops::Shl::shl(IBig::from(1), 1075usize));
		let angle = Angle::rational_pi(tiny)?;
		expect_eq!(
			angle
				.evaluate(&std::collections::BTreeMap::new())?
				.to_bits(),
			2
		);
		Ok(())
	}
}
