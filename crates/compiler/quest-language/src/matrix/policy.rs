//! Matrix allocation budgets and sequential column-major multiplication.
use super::{Error, Result};
use faer::{Accum, Mat, MatRef, Par, mat::AsMatRef, traits::Conjugate};
use num_complex::Complex64;

#[derive(Debug, Clone, Copy)]
pub struct MatrixPolicy {
	pub max_bytes: usize,
}
impl Default for MatrixPolicy {
	fn default() -> Self {
		Self {
			max_bytes: 64 * 1024 * 1024,
		}
	}
}
impl MatrixPolicy {
	/// # Errors
	/// Rejects invalid dimensions, nonfinite values, failed numerical admission, and allocation limits.
	pub fn check(self, dim: usize, copies: usize) -> Result<usize> {
		// faer 0.24 aligns POD columns to 64 bytes (four Complex64 values).
		let rows = dim
			.checked_next_multiple_of(4)
			.ok_or(Error::Budget("matrix column padding"))?;
		let bytes = rows
			.checked_mul(dim)
			.and_then(|n| n.checked_mul(size_of::<Complex64>()))
			.filter(|n| isize::try_from(*n).is_ok())
			.ok_or(Error::Budget("matrix dimension overflow"))?;
		if bytes
			.checked_mul(copies)
			.ok_or(Error::Budget("matrix scratch overflow"))?
			> self.max_bytes
		{
			return Err(Error::Budget("matrix bytes"));
		}
		Ok(bytes)
	}
}

/// # Errors
/// Rejects invalid dimensions, nonfinite values, failed numerical admission, and allocation limits.
pub fn allocate(
	dim: usize,
	policy: MatrixPolicy,
	value: impl FnMut(usize, usize) -> Complex64,
) -> Result<Mat<Complex64>> {
	policy.check(dim, 1)?;
	let mut matrix = Mat::new();
	matrix
		.try_reserve(dim, dim)
		.map_err(|_| Error::Budget("matrix allocation failed"))?;
	// The reservation above makes resize initialization allocation-free.
	matrix.resize_with(dim, dim, value);
	Ok(matrix)
}

// Column matvec kernels avoid hidden GEMM packing allocations. faer 0.24's
// sequential col-major/row-major matvec paths use no dynamic scratch. Inputs
// here are admitted owned column-major matrices, or their adjoint views.
pub(super) fn multiply_into<T: Conjugate<Canonical = Complex64>>(
	mut out: Mat<Complex64>,
	lhs: impl AsMatRef<T = T, Rows = usize, Cols = usize>,
	rhs: MatRef<'_, Complex64>,
	accum: Accum,
) -> Mat<Complex64> {
	let lhs = lhs.as_mat_ref();
	for col in 0..rhs.ncols() {
		faer::linalg::matmul::matmul(
			out.as_mut().submatrix_mut(0, col, lhs.nrows(), 1),
			accum,
			lhs,
			rhs.submatrix(0, col, rhs.nrows(), 1),
			Complex64::new(1.0, 0.0),
			Par::Seq,
		);
	}
	out
}
