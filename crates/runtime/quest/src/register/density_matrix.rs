//! Density-matrix entry access, block writes, snapshots and dephasing.
use super::packing::{matrix, pack_matrix};
use super::{DensityMatrix, Register};
use crate::{Complex64, Error, Probability, Result, error::BackendResult, values::bytes_for};
use faer::{Mat, MatRef, traits::Conjugate};

impl Register<'_, DensityMatrix> {
	/// # Errors
	/// Rejects out-of-range matrix coordinates or native read failure.
	pub fn entry(&self, row: usize, col: usize) -> Result<Complex64> {
		self.require_determinate()?;
		if row >= self.dimension() || col >= self.dimension() {
			return Err(Error::Index {
				index: row.max(col),
				bound: self.dimension(),
			});
		}
		let value = quest_sys::get_density_qureg_amp(
			&self.native,
			i64::try_from(row).map_err(|_| Error::Overflow)?,
			i64::try_from(col).map_err(|_| Error::Overflow)?,
		)
		.context("reading density entry")?;
		Ok(Complex64::new(value.re, value.im))
	}
	/// Write a logical rectangular matrix view without changing its orientation.
	/// This is a raw state edit; positive semidefiniteness is the caller's model choice.
	/// # Errors
	/// Rejects out-of-range blocks, nonfinite entries, resource limits, or native write failure.
	pub fn write_block<T: Conjugate<Canonical = Complex64>>(
		&mut self,
		row: usize,
		col: usize,
		view: MatRef<'_, T>,
	) -> Result<()> {
		self.require_determinate()?;
		if row.checked_add(view.nrows()).ok_or(Error::Overflow)? > self.dimension()
			|| col.checked_add(view.ncols()).ok_or(Error::Overflow)? > self.dimension()
		{
			return Err(Error::Value("density block outside register"));
		}
		let count = view
			.nrows()
			.checked_mul(view.ncols())
			.ok_or(Error::Overflow)?;
		let _scratch = self.resources().reserve(bytes_for(count, 4)?)?;
		let values = pack_matrix(view)?;
		quest_sys::set_density_qureg_amps(
			self.pin(),
			i64::try_from(row).map_err(|_| Error::Overflow)?,
			i64::try_from(col).map_err(|_| Error::Overflow)?,
			&values,
			i64::try_from(view.nrows()).map_err(|_| Error::Overflow)?,
			i64::try_from(view.ncols()).map_err(|_| Error::Overflow)?,
		)
		.context("writing density block")
	}
	/// # Errors
	/// Rejects allocation overflow, memory budget exhaustion, or native read failure.
	pub fn snapshot(&self) -> Result<Mat<Complex64>> {
		self.require_determinate()?;
		let entries = self
			.dimension()
			.checked_add(4)
			.and_then(|n| n.checked_mul(self.dimension()))
			.ok_or(Error::Overflow)?;
		let _scratch = self.resources().reserve(bytes_for(entries, 3)?)?;
		let mut out = matrix(self.dimension(), self.dimension())?;
		// Bounded column blocks avoid the native rectangular getter's transpose scratch growing with the full density matrix.
		for c in 0..self.dimension() {
			for r in (0..self.dimension()).step_by(4096) {
				let rows = self
					.dimension()
					.checked_sub(r)
					.ok_or(Error::Overflow)?
					.min(4096);
				let buffer = quest_sys::get_density_qureg_amps(
					&self.native,
					i64::try_from(r).map_err(|_| Error::Overflow)?,
					i64::try_from(c).map_err(|_| Error::Overflow)?,
					i64::try_from(rows).map_err(|_| Error::Overflow)?,
					1,
				)
				.context("exporting density snapshot")?;
				for (i, v) in buffer.into_iter().enumerate() {
					out[(r.checked_add(i).ok_or(Error::Overflow)?, c)] = Complex64::new(v.re, v.im);
				}
			}
		}
		Ok(out)
	}
	/// # Errors
	/// Rejects an out-of-range qubit or native channel failure.
	pub fn dephase(&mut self, qubit: usize, probability: Probability) -> Result<()> {
		let q = self.check_qubit(qubit)?;
		quest_sys::mix_dephasing(self.pin(), q, probability.get()).context("applying dephasing")
	}
}
