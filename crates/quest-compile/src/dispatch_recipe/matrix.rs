use crate::{Error, NumericalOperator, Result};
use num_complex::Complex64;

/// Process-local identity for a signed descriptor or a physical native pair.
///
/// Compare keys only while retaining their source operators. Never serialize
/// them or use their ordering to decide native allocation order across ranks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct MatrixKey {
	storage: usize,
	evidence: [u64; 3],
	controls: usize,
	active: usize,
}

/// The facade's exact signed-control embedding and two native matrix variants.
#[derive(Debug, Clone, Copy)]
pub struct MatrixRecipe<'a> {
	source: &'a NumericalOperator,
	controls: &'a [bool],
	dimension: usize,
	active: usize,
}
impl<'a> MatrixRecipe<'a> {
	/// # Errors
	/// Rejects dimensions that cannot be represented or sized.
	pub fn new(source: &'a NumericalOperator, controls: &'a [bool]) -> Result<Self> {
		let factor = 1usize
			.checked_shl(u32::try_from(controls.len()).map_err(|_| Error::MatrixDimension)?)
			.ok_or(Error::MatrixDimension)?;
		let dimension = source
			.dimension()
			.checked_mul(factor)
			.ok_or(Error::MatrixDimension)?
			.max(2);
		// The native bridge represents dimensions and indices with signed 64-bit integers.
		i64::try_from(dimension).map_err(|_| Error::MatrixDimension)?;
		let active = controls
			.iter()
			.enumerate()
			.fold(0usize, |mask, (bit, enabled)| {
				mask | (usize::from(*enabled) << bit)
			});
		Ok(Self {
			source,
			controls,
			dimension,
			active,
		})
	}
	#[must_use]
	pub const fn dimension(self) -> usize {
		self.dimension
	}
	#[must_use]
	pub const fn width(self) -> u32 {
		self.dimension.ilog2()
	}
	#[must_use]
	pub const fn is_diagonal(self) -> bool {
		self.source.is_diagonal()
	}
	/// Native dense control dispatch is authorized only by this operator's evidence.
	#[must_use]
	pub const fn uses_native_controls(self) -> bool {
		self.source.unitary_evidence().is_some() && !self.source.is_diagonal()
	}
	#[must_use]
	pub fn native_dimension(self) -> usize {
		if self.uses_native_controls() {
			self.source.dimension()
		} else {
			self.dimension
		}
	}
	#[must_use]
	pub const fn native_variant_count(self) -> usize {
		2
	}
	#[must_use]
	pub const fn native_apply_calls(self, density: bool) -> usize {
		if density && !self.uses_native_controls() {
			2
		} else {
			1
		}
	}
	#[must_use]
	pub const fn signed_profile(self) -> &'a [bool] {
		self.controls
	}
	#[must_use]
	pub fn storage_identity(self) -> usize {
		self.source.view().as_ptr().addr()
	}
	/// Retained storage, exact evidence and the entire ordered control profile.
	/// The checked dimension guarantees that all signed states fit in `active`.
	#[must_use]
	pub fn profile_key(self) -> MatrixKey {
		MatrixKey {
			storage: self.storage_identity(),
			evidence: self.source.evidence_identity(),
			controls: self.controls.len(),
			active: self.active,
		}
	}
	/// Only a dense unitary with individual evidence receives its controls
	/// separately at dispatch. Every embedding keeps its signed profile.
	#[must_use]
	pub fn pair_key(self) -> MatrixKey {
		let mut key = self.profile_key();
		if self.uses_native_controls() {
			key.controls = 0;
			key.active = 0;
		}
		key
	}
	/// Bytes of native forward and adjoint entries, excluding padding and GPU mirrors.
	/// # Errors
	/// Rejects byte-count overflow.
	pub fn payload_bytes(self) -> Result<usize> {
		let entries = if self.is_diagonal() {
			self.native_dimension()
		} else {
			self.native_dimension()
				.checked_mul(self.native_dimension())
				.ok_or(Error::Budget("matrix payload overflow"))?
		};
		entries
			.checked_mul(size_of::<Complex64>())
			.and_then(|n| n.checked_mul(2))
			.ok_or(Error::Budget("matrix payload overflow"))
	}
	/// Forward entry of the complete logical signed-control operator.
	#[must_use]
	#[expect(
		clippy::arithmetic_side_effects,
		reason = "source matrix admission guarantees a nonzero dimension"
	)]
	pub fn value(self, row: usize, col: usize) -> Complex64 {
		let local = self.source.dimension();
		if local == 1 && self.controls.is_empty() {
			if row == col {
				self.source.view()[(0, 0)]
			} else {
				Complex64::new(0.0, 0.0)
			}
		} else if row / local == self.active && col / local == self.active {
			self.source.view()[(row % local, col % local)]
		} else if row == col {
			Complex64::new(1.0, 0.0)
		} else {
			Complex64::new(0.0, 0.0)
		}
	}
	/// Adjoint entry of the complete logical signed-control operator.
	#[must_use]
	pub fn adjoint_value(self, row: usize, col: usize) -> Complex64 {
		self.value(col, row).conj()
	}
}
