//! Checked byte counts and exact-capacity host buffers.
use crate::{Error, Result};

pub fn bytes_for(elements: usize, copies: usize) -> Result<usize> {
	elements
		.checked_mul(std::mem::size_of::<crate::Complex64>())
		.and_then(|n| n.checked_mul(copies))
		.filter(|&n| isize::try_from(n).is_ok())
		.ok_or(Error::Overflow)
}
pub fn reserve_vec<T>(len: usize) -> Result<Vec<T>> {
	let mut out = Vec::new();
	out.try_reserve_exact(len).map_err(|_| Error::Allocation)?;
	Ok(out)
}

/// Matrix admission charges exact lengths before staging each buffer.
pub fn matrix_buffer<T>(len: usize) -> Result<Vec<T>> {
	let buffer = reserve_vec(len)?;
	if buffer.capacity() != len {
		return Err(Error::Allocation);
	}
	Ok(buffer)
}
