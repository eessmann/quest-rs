//! Logical complex matrix packing into `QuEST` row-major buffers.
use crate::{Complex64, Error, Result, values::reserve_vec};
use faer::{Mat, MatRef, traits::Conjugate};

pub fn logical<T: Conjugate<Canonical = Complex64>>(
	view: MatRef<'_, T>,
	row: usize,
	col: usize,
) -> Complex64 {
	let value = view.canonical()[(row, col)];
	if T::IS_CANONICAL { value } else { value.conj() }
}
pub fn matrix(rows: usize, cols: usize) -> Result<Mat<Complex64>> {
	let mut out = Mat::new();
	out.try_reserve(rows, cols).map_err(|_| Error::Allocation)?;
	out.resize_with(rows, cols, |_, _| Complex64::new(0., 0.));
	Ok(out)
}
pub fn pack(
	values: impl Iterator<Item = Complex64>,
	count: usize,
) -> Result<Vec<quest_sys::QuestComplex>> {
	let mut buffer = reserve_vec(count)?;
	for v in values {
		if !v.re.is_finite() || !v.im.is_finite() {
			return Err(Error::Value("amplitudes must be finite"));
		}
		buffer.push(quest_sys::QuestComplex { re: v.re, im: v.im });
	}
	Ok(buffer)
}

/// Pack the logical view, including conjugation, in the bridge's row-major order.
pub fn pack_matrix<T: Conjugate<Canonical = Complex64>>(
	view: MatRef<'_, T>,
) -> Result<Vec<quest_sys::QuestComplex>> {
	let count = view
		.nrows()
		.checked_mul(view.ncols())
		.ok_or(Error::Overflow)?;
	pack(
		(0..view.nrows()).flat_map(|row| (0..view.ncols()).map(move |col| logical(view, row, col))),
		count,
	)
}
