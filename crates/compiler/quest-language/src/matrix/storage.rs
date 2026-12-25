//! Identity of the backing allocation, independent of numerical evidence.
use super::NumericalOperator;
use faer::Mat;
use num_complex::Complex64;
use std::{cmp::Ordering, sync::Arc};

/// A key for one live matrix allocation. Holding this key retains the matrix.
/// Ordering is local to the current process.
#[derive(Clone, Debug)]
pub struct MatrixStorage {
	matrix: Arc<Mat<Complex64>>,
	bytes: usize,
}
impl MatrixStorage {
	/// Padded matrix payload in bytes.
	#[must_use]
	pub const fn bytes(&self) -> usize {
		self.bytes
	}
}
impl PartialEq for MatrixStorage {
	fn eq(&self, other: &Self) -> bool {
		Arc::ptr_eq(&self.matrix, &other.matrix)
	}
}
impl Eq for MatrixStorage {}
impl Ord for MatrixStorage {
	fn cmp(&self, other: &Self) -> Ordering {
		Arc::as_ptr(&self.matrix).cmp(&Arc::as_ptr(&other.matrix))
	}
}
impl PartialOrd for MatrixStorage {
	fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
		Some(self.cmp(other))
	}
}
impl NumericalOperator {
	/// Retain this allocation for a scoped storage walk.
	#[must_use]
	pub fn storage(&self) -> MatrixStorage {
		MatrixStorage {
			matrix: Arc::clone(&self.matrix),
			bytes: self.bytes,
		}
	}
}
