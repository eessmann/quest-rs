//! Compact owning source descriptions and stable accidental-integrity fingerprints.
use crate::encoding::LogicalSpace;
use crate::matching::{MatchingHeader, bit};
use crate::structured::{StructuredStencilEncoding, TensorShiftEncoding};
use crate::{Error, NumericalPolicy, Result};
use std::ops::Range;

/// Computational projector, stored independently of the Hilbert-space dimension.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompactProjector {
	pub fixed_mask: usize,
	pub fixed_value: usize,
	pub logical_range: Range<usize>,
}
impl CompactProjector {
	/// Borrow the compact description as the conventional ordered logical space.
	/// # Errors
	/// Rejects invalid bits, ranges, widths, or descriptor storage budgets.
	pub fn logical_space<Side>(
		&self,
		num_qubits: usize,
		policy: NumericalPolicy,
	) -> Result<LogicalSpace<Side>> {
		LogicalSpace::constrained_range(
			bit(num_qubits)?,
			self.fixed_mask,
			self.fixed_value,
			self.logical_range.clone(),
			policy,
		)
	}
	/// Stream disjoint bit cubes without allocating an expanded coordinate list.
	/// # Errors
	/// Rejects invalid descriptors and propagates visitor errors.
	pub fn visit_cubes(
		&self,
		num_qubits: usize,
		mut visitor: impl FnMut(usize, usize) -> Result<()>,
	) -> Result<()> {
		self.logical_space::<crate::encoding::Left>(num_qubits, NumericalPolicy::default())?;
		let full = bit(num_qubits)?
			.checked_sub(1)
			.ok_or(Error::Budget("projector width"))?;
		let free = full & !self.fixed_mask;
		let mut start = self.logical_range.start;
		while start < self.logical_range.end {
			let remaining = self
				.logical_range
				.end
				.checked_sub(start)
				.ok_or(Error::Budget("projector range"))?;
			let exponent = start.trailing_zeros().min(remaining.ilog2());
			let size =
				bit(usize::try_from(exponent).map_err(|_| Error::Budget("projector cube"))?)?;
			let varying = deposit(
				size.checked_sub(1).ok_or(Error::Budget("projector cube"))?,
				free,
			);
			visitor(full & !varying, self.fixed_value | deposit(start, free))?;
			start = start
				.checked_add(size)
				.ok_or(Error::Budget("projector range"))?;
		}
		Ok(())
	}
}
const fn deposit(mut packed: usize, mut mask: usize) -> usize {
	let mut value = 0;
	while mask != 0 {
		let low = 1usize << mask.trailing_zeros();
		if packed & 1 != 0 {
			value |= low;
		}
		packed >>= 1;
		mask &= mask.wrapping_sub(1);
	}
	value
}
/// Physical source layout, including work bits and their clean preparation sector.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EncodingLayout {
	pub num_qubits: usize,
	pub system_mask: usize,
	pub workspace_mask: usize,
	pub clean_workspace_mask: usize,
	pub clean_workspace_value: usize,
}
/// Explicit error attestations. `None` means no independent numerical bound is supplied.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EncodingErrors {
	pub preparation: Option<f64>,
	pub encoding: Option<f64>,
	pub binary64_parameters: bool,
}
/// Portable scalar identity and projector contract for one particular whole unitary.
/// Fingerprints detect accidental mismatches; they are not cryptographic proofs.
#[derive(Clone, Debug, PartialEq)]
pub struct EncodingDescriptor {
	pub rows: usize,
	pub cols: usize,
	pub normalization: f64,
	pub layout: EncodingLayout,
	pub left: CompactProjector,
	pub right: CompactProjector,
	pub errors: EncodingErrors,
	/// Declared operator provenance; arithmetic term ordering does not change it.
	pub source_identity: u64,
	/// Particular whole-unitary recipe, including color ordering and failure completion.
	pub construction_identity: u64,
}
impl EncodingDescriptor {
	/// # Errors
	/// Rejects inconsistent widths, projector dimensions, workspace or error bounds.
	pub fn validate(&self) -> Result<()> {
		let full = bit(self.layout.num_qubits)?
			.checked_sub(1)
			.ok_or(Error::Budget("encoding width"))?;
		let layout = self.layout;
		if !self.normalization.is_finite()
			|| self.normalization <= 0.0
			|| layout.system_mask & layout.workspace_mask != 0
			|| layout.system_mask | layout.workspace_mask != full
			|| layout.clean_workspace_mask & !layout.workspace_mask != 0
			|| layout.clean_workspace_value & !layout.clean_workspace_mask != 0
		{
			return Err(Error::Encoding(
				"invalid owning encoding layout/normalization",
			));
		}
		for projector in [&self.left, &self.right] {
			if projector.fixed_mask & layout.clean_workspace_mask != layout.clean_workspace_mask
				|| projector.fixed_value & layout.clean_workspace_mask
					!= layout.clean_workspace_value
			{
				return Err(Error::Encoding("projector disagrees with clean workspace"));
			}
		}
		for bound in [self.errors.preparation, self.errors.encoding]
			.into_iter()
			.flatten()
		{
			if !bound.is_finite() || bound < 0.0 {
				return Err(Error::Encoding("invalid encoding error bound"));
			}
		}
		if self
			.left
			.logical_space::<crate::encoding::Left>(layout.num_qubits, NumericalPolicy::default())?
			.logical_dimension()
			!= self.rows
			|| self
				.right
				.logical_space::<crate::encoding::Right>(
					layout.num_qubits,
					NumericalPolicy::default(),
				)?
				.logical_dimension()
				!= self.cols
		{
			return Err(Error::Encoding("owning encoding logical dimensions"));
		}
		Ok(())
	}
	/// Adapt a scalar matching manifest without retaining its source records.
	/// # Errors
	/// Rejects invalid matching widths, dimensions and normalization.
	pub fn from_matching_header(header: MatchingHeader) -> Result<Self> {
		header.validate()?;
		let system_mask = header
			.system_dimension()?
			.checked_sub(1)
			.and_then(|m| m.checked_mul(2))
			.ok_or(Error::Budget("matching layout"))?;
		let mut result = flagged_descriptor(
			header.num_qubits()?,
			system_mask,
			header.rows,
			header.cols,
			header.alpha,
			header.source_identity,
			fingerprint([
				0x4d41_5443_4849_4e47,
				header.record_digest,
				identity_word(header.record_count)?,
				header.beta.to_bits(),
				identity_word(header.num_colors)?,
			]),
		)?;
		result.errors.encoding = None;
		Ok(result)
	}
}
pub(super) fn flagged_descriptor(
	width: usize,
	system_mask: usize,
	rows: usize,
	cols: usize,
	alpha: f64,
	source: u64,
	construction: u64,
) -> Result<EncodingDescriptor> {
	let workspace_mask = bit(width)?
		.checked_sub(1)
		.ok_or(Error::Budget("encoding layout"))?
		& !system_mask;
	let result = EncodingDescriptor {
		rows,
		cols,
		normalization: alpha,
		layout: EncodingLayout {
			num_qubits: width,
			system_mask,
			workspace_mask,
			clean_workspace_mask: workspace_mask,
			clean_workspace_value: 0,
		},
		left: CompactProjector {
			fixed_mask: workspace_mask,
			fixed_value: 0,
			logical_range: 0..rows,
		},
		right: CompactProjector {
			fixed_mask: workspace_mask,
			fixed_value: 0,
			logical_range: 0..cols,
		},
		errors: EncodingErrors {
			preparation: Some(0.0),
			encoding: None,
			binary64_parameters: true,
		},
		source_identity: source,
		construction_identity: construction,
	};
	result.validate()?;
	Ok(result)
}
// Feed bytes, not whole words: even numbers of binary64 sign-bit changes
// otherwise cancel identically under XOR and multiplication by an odd value.
// This remains a bounded accidental-integrity fingerprint, not authentication.
pub fn fingerprint_word(mut hash: u64, word: u64) -> u64 {
	for byte in word.to_le_bytes() {
		hash = (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
	}
	hash
}
pub fn fingerprint(words: impl IntoIterator<Item = u64>) -> u64 {
	words
		.into_iter()
		.fold(0xcbf2_9ce4_8422_2325, fingerprint_word)
}
pub(super) fn identity_word(value: usize) -> Result<u64> {
	u64::try_from(value).map_err(|_| Error::Budget("encoding identity word"))
}
pub fn shift_source_identity(encoding: &TensorShiftEncoding) -> Result<u64> {
	// Independent disjoint additions commute; operand declaration order belongs
	// to the construction recipe, not the mathematical permutation.
	let mut digest = 0u64;
	for shift in encoding.shifts() {
		if shift.offset() != 0 {
			digest = digest.wrapping_add(crate::matching::record_fingerprint(
				0x5348_4652_4543_5632,
				[
					identity_word(shift.start())?,
					identity_word(shift.width())?,
					identity_word(shift.offset())?,
				],
			));
		}
	}
	Ok(fingerprint([
		0x5348_4653_4f55_5232,
		identity_word(encoding.num_qubits())?,
		digest,
	]))
}
pub(super) fn shift_identity(encoding: &TensorShiftEncoding) -> Result<u64> {
	let mut hash = fingerprint([identity_word(encoding.num_qubits())?]);
	for shift in encoding.shifts() {
		hash = fingerprint([
			hash,
			identity_word(shift.start())?,
			identity_word(shift.width())?,
			identity_word(shift.offset())?,
		]);
	}
	Ok(hash)
}

pub fn stencil_source_identity(encoding: &StructuredStencilEncoding) -> Result<u64> {
	let mut digest = 0_u64;
	for term in encoding.terms() {
		digest = digest.wrapping_add(crate::matching::record_fingerprint(
			0x5354_4e52_4543_5632,
			[
				term.weight().re.to_bits(),
				term.weight().im.to_bits(),
				term.shift().cached_source_identity(),
			],
		));
	}
	Ok(fingerprint([
		0x5354_4e53_4f55_5232,
		identity_word(encoding.system_qubits())?,
		digest,
	]))
}
