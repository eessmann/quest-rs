//! Checked deterministic MPI byte-count chunking.
use crate::{Error, Result};
use std::ops::Range;

/// Checked deterministic byte-count chunking, without allocating a count table.
#[derive(Clone, Debug)]
pub struct CountChunks {
	next: usize,
	total: usize,
	elements_per_chunk: usize,
}
impl CountChunks {
	/// # Errors
	/// Rejects zero or oversized element widths and native signed-index overflow.
	pub fn new(total: usize, element_bytes: usize) -> Result<Self> {
		i64::try_from(total).map_err(|_| Error::Overflow)?;
		let elements_per_chunk = usize::try_from(i32::MAX)
			.map_err(|_| Error::Overflow)?
			.checked_div(element_bytes)
			.filter(|&n| n != 0)
			.ok_or(Error::Value("invalid MPI frame element width"))?;
		Ok(Self {
			next: 0,
			total,
			elements_per_chunk,
		})
	}
}
impl Iterator for CountChunks {
	type Item = Range<usize>;
	fn next(&mut self) -> Option<Self::Item> {
		if self.next == self.total {
			return None;
		}
		let start = self.next;
		self.next = start
			.saturating_add(self.elements_per_chunk)
			.min(self.total);
		Some(start..self.next)
	}
}
