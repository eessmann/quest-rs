//! Immutable finite numerical operator storage and checked operations.
use super::{
	Error, MatrixPolicy, Result, UnitaryAdmission, UnitaryEvidence, allocate, policy::multiply_into,
};
use faer::{Accum, Mat, MatRef, mat::AsMatRef, traits::Conjugate};
use num_complex::Complex64;
use std::sync::Arc;

/// Immutable, finite numerical data. Approximate admission never makes this an
/// exact symbolic gate, and therefore this type deliberately has no `inverse`.
#[derive(Debug, Clone)]
pub struct NumericalOperator {
	pub(super) matrix: Arc<Mat<Complex64>>,
	pub(super) bytes: usize,
	num_qubits: usize,
	diagonal: bool,
	unitary: Option<UnitaryEvidence>,
}

const fn operator_dimension(rows: usize, cols: usize) -> Result<usize> {
	if rows != cols || !rows.is_power_of_two() {
		return Err(Error::MatrixShape);
	}
	Ok(rows)
}

// Conjugation preserves finiteness and structural zeros. Inspect the canonical
// view once, before copying borrowed storage or publishing an owned operator.
fn checked_diagonal(matrix: MatRef<'_, Complex64>) -> Result<bool> {
	let mut diagonal = true;
	for col in 0..matrix.ncols() {
		for row in 0..matrix.nrows() {
			let value = matrix[(row, col)];
			if !value.re.is_finite() || !value.im.is_finite() {
				return Err(Error::NonFinite);
			}
			diagonal &= row == col || value == Complex64::new(0.0, 0.0);
		}
	}
	Ok(diagonal)
}

impl NumericalOperator {
	/// # Errors
	/// Rejects invalid matrix shape, nonfinite entries, or a matrix exceeding the allocation budget.
	pub fn from_view<T: Conjugate<Canonical = Complex64>>(
		view: impl AsMatRef<T = T, Rows = usize, Cols = usize>,
		policy: MatrixPolicy,
	) -> Result<Self> {
		let view = view.as_mat_ref();
		let dim = operator_dimension(view.nrows(), view.ncols())?;
		policy.check(dim, 1)?;
		let canonical = view.canonical();
		let diagonal = checked_diagonal(canonical)?;
		let conjugated = faer::Conj::get::<T>() == faer::Conj::Yes;
		let matrix = allocate(dim, policy, |r, c| {
			let x = canonical[(r, c)];
			if conjugated { x.conj() } else { x }
		})?;
		Self::from_checked(matrix, diagonal)
	}
	/// Compact caller-owned storage before retaining it. faer exposes the
	/// padded row stride but keeps the allocated column capacity private.
	/// # Errors
	/// Rejects invalid shapes, nonfinite entries and allocation failures.
	#[doc(hidden)]
	pub fn from_owned(matrix: Mat<Complex64>) -> Result<Self> {
		Self::from_view(
			matrix,
			MatrixPolicy {
				max_bytes: usize::MAX,
			},
		)
	}
	/// Build directly in a compact allocation admitted by the caller's policy.
	/// # Errors
	/// Rejects invalid shapes, nonfinite entries and allocation failures.
	#[doc(hidden)]
	pub fn from_fn(
		dimension: usize,
		policy: MatrixPolicy,
		value: impl FnMut(usize, usize) -> Complex64,
	) -> Result<Self> {
		operator_dimension(dimension, dimension)?;
		Self::from_compact(allocate(dimension, policy, value)?)
	}

	// Only matrices freshly created by allocate have exactly ncols() columns.
	fn from_compact(matrix: Mat<Complex64>) -> Result<Self> {
		let diagonal = checked_diagonal(matrix.as_ref())?;
		Self::from_checked(matrix, diagonal)
	}
	fn from_checked(matrix: Mat<Complex64>, diagonal: bool) -> Result<Self> {
		let bytes = usize::try_from(matrix.col_stride())
			.ok()
			.and_then(|stride| stride.checked_mul(matrix.ncols()))
			.and_then(|entries| entries.checked_mul(size_of::<Complex64>()))
			.ok_or(Error::Budget("matrix storage"))?;
		let num_qubits = usize::try_from(matrix.nrows().ilog2())
			.map_err(|_| Error::Budget("matrix qubit count"))?;
		Ok(Self {
			diagonal,
			matrix: Arc::new(matrix),
			bytes,
			num_qubits,
			unitary: None,
		})
	}
	#[must_use]
	pub fn view(&self) -> MatRef<'_, Complex64> {
		self.matrix.as_ref().as_ref()
	}
	#[must_use]
	pub fn dimension(&self) -> usize {
		self.matrix.nrows()
	}
	#[must_use]
	pub const fn num_qubits(&self) -> usize {
		self.num_qubits
	}
	#[must_use]
	pub const fn bytes(&self) -> usize {
		self.bytes
	}
	/// Exact structural zeros, independent of approximate unitary admission.
	#[must_use]
	pub const fn is_diagonal(&self) -> bool {
		self.diagonal
	}

	/// Validate this individual opaque operator, retaining the immutable matrix.
	///
	/// Work bounds conservatively count complex Gram products and reductions.
	/// This does not grant exact symbolic inverse/cancellation privileges; derived
	/// matrices must be admitted independently before using numerical unitary dispatch.
	/// # Errors
	/// Rejects invalid tolerance, exhausted work/storage, or excess Gram residual.
	pub fn admit_unitary(
		mut self,
		tolerance: f64,
		policy: MatrixPolicy,
		max_work: usize,
	) -> Result<Self> {
		let dimension = self.dimension();
		let square = dimension
			.checked_mul(dimension)
			.ok_or(Error::Budget("unitary work overflow"))?;
		let work = square
			.checked_mul(dimension)
			.and_then(|n| n.checked_mul(2))
			.and_then(|n| square.checked_mul(3).and_then(|extra| n.checked_add(extra)))
			.ok_or(Error::Budget("unitary work overflow"))?;
		if work > max_work {
			return Err(Error::Budget("unitary validation work"));
		}
		let checked = self.check_unitary(tolerance, policy)?;
		self.unitary = Some(UnitaryEvidence::new(checked.residual, checked.tolerance));
		Ok(self)
	}
	/// Independent per-operator numerical evidence, never inferred from an enclosing oracle.
	#[must_use]
	pub const fn unitary_evidence(&self) -> Option<UnitaryEvidence> {
		self.unitary
	}
	/// Versioned deterministic evidence identity. General storage uses a separate mode.
	#[must_use]
	pub const fn evidence_identity(&self) -> [u64; 3] {
		match self.unitary {
			None => [0, 0, 0],
			Some(evidence) => [
				1,
				evidence.residual().to_bits(),
				evidence.tolerance().to_bits(),
			],
		}
	}

	/// Embed logical targets and signed controls into a larger ordered interface.
	/// # Errors
	/// Rejects overlap, dimensions, integer overflow and allocation budgets.
	pub fn embedded(
		&self,
		positions: &[usize],
		controls: &[(usize, bool)],
		width: usize,
		policy: MatrixPolicy,
	) -> Result<Self> {
		let dimension = 1usize
			.checked_shl(u32::try_from(width).map_err(|_| Error::MatrixDimension)?)
			.ok_or(Error::MatrixDimension)?;
		if positions.len() != self.num_qubits {
			return Err(Error::MatrixDimension);
		}
		let mut mask = 0usize;
		for position in positions
			.iter()
			.copied()
			.chain(controls.iter().map(|(bit, _)| *bit))
		{
			if position >= width {
				return Err(Error::MatrixDimension);
			}
			let bit = 1usize
				.checked_shl(u32::try_from(position).map_err(|_| Error::MatrixDimension)?)
				.ok_or(Error::MatrixDimension)?;
			if mask & bit != 0 {
				return Err(Error::MatrixDimension);
			}
			mask |= bit;
		}
		let target_mask = positions.iter().try_fold(0usize, |mask, bit| {
			Ok::<usize, Error>(
				mask | 1usize
					.checked_shl(u32::try_from(*bit).map_err(|_| Error::MatrixDimension)?)
					.ok_or(Error::MatrixDimension)?,
			)
		})?;
		// Width and positions were checked before allocation; closure arithmetic cannot overflow.
		let project = |basis: usize| {
			positions
				.iter()
				.enumerate()
				.fold(0usize, |local, (bit, position)| {
					local | (((basis >> position) & 1) << bit)
				})
		};
		Self::from_fn(dimension, policy, |row, col| {
			if controls
				.iter()
				.all(|(bit, positive)| ((col >> bit) & 1) == usize::from(*positive))
			{
				if row & !target_mask == col & !target_mask {
					self.view()[(project(row), project(col))]
				} else {
					Complex64::new(0.0, 0.0)
				}
			} else {
				Complex64::new(f64::from(row == col), 0.0)
			}
		})
	}
	/// # Errors
	/// Returns an error if allocating the conjugate transpose exceeds the matrix budget.
	pub fn conjugate_transpose(&self, policy: MatrixPolicy) -> Result<Self> {
		Self::from_view(self.view().adjoint(), policy)
	}
	/// Returns self * rhs, using an explicitly sequential faer kernel.
	/// # Errors
	/// Rejects unequal dimensions, insufficient matrix budget, or nonfinite product entries.
	pub fn product(&self, rhs: &Self, policy: MatrixPolicy) -> Result<Self> {
		if self.dimension() != rhs.dimension() {
			return Err(Error::MatrixDimension);
		}
		policy.check(self.dimension(), 3)?;
		let mut out = allocate(self.dimension(), policy, |_, _| Complex64::new(0.0, 0.0))?;
		multiply_into(&mut out, self.view(), rhs.view(), Accum::Replace);
		Self::from_compact(out)
	}
	/// faer's norm reduction is sequential and does not consult global Par.
	#[must_use]
	pub fn frobenius_norm(&self) -> f64 {
		self.view().norm_l2()
	}
	#[expect(
		clippy::arithmetic_side_effects,
		reason = "Complex floating point subtraction cannot panic; residual finiteness is checked"
	)]
	/// # Errors
	/// Rejects insufficient matrix budget or a nonfinite residual.
	pub fn unitarity_residual(&self, policy: MatrixPolicy) -> Result<f64> {
		policy.check(self.dimension(), 2)?;
		let mut gram = allocate(self.dimension(), policy, |_, _| Complex64::new(0.0, 0.0))?;
		multiply_into(
			&mut gram,
			self.view().adjoint(),
			self.view(),
			Accum::Replace,
		);
		for i in 0..self.dimension() {
			gram[(i, i)] -= Complex64::new(1.0, 0.0);
		}
		let residual = gram.norm_l2();
		if !residual.is_finite() {
			return Err(Error::NonFinite);
		}
		Ok(residual)
	}
	/// # Errors
	/// Rejects invalid tolerance, excess residual, or insufficient matrix budget.
	pub fn check_unitary(&self, tolerance: f64, policy: MatrixPolicy) -> Result<UnitaryAdmission> {
		if !tolerance.is_finite() || tolerance < 0.0 {
			return Err(Error::NonFinite);
		}
		let residual = self.unitarity_residual(policy)?;
		if residual > tolerance {
			return Err(Error::Unitarity {
				residual,
				tolerance,
			});
		}
		Ok(UnitaryAdmission {
			residual,
			tolerance,
		})
	}
}
