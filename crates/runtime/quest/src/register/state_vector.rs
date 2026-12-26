//! State-vector amplitude access, snapshots and density-matrix promotion.
use super::packing::matrix;
use super::{DensityMatrix, Register, StateVector};
use crate::{
	Complex64, Error, Result,
	error::BackendResult,
	values::{bytes_for, reserve_vec},
};
use faer::Mat;

impl<'env> Register<'env, StateVector> {
	/// # Errors
	/// Rejects out-of-range indices or native read failure.
	pub fn amplitude(&self, index: usize) -> Result<Complex64> {
		self.require_determinate()?;
		if index >= self.dimension() {
			return Err(Error::Index {
				index,
				bound: self.dimension(),
			});
		}
		let value = quest_sys::get_qureg_amp(
			&self.native,
			i64::try_from(index).map_err(|_| Error::Overflow)?,
		)
		.context("reading amplitude")?;
		Ok(Complex64::new(value.re, value.im))
	}
	/// # Errors
	/// Rejects out-of-range intervals, allocation limits, or native read failure.
	pub fn amplitudes(&self, start: usize, count: usize) -> Result<Vec<Complex64>> {
		self.require_determinate()?;
		if start.checked_add(count).ok_or(Error::Overflow)? > self.dimension() {
			return Err(Error::Index {
				index: start,
				bound: self.dimension(),
			});
		}
		let _scratch = self.resources().reserve(bytes_for(count, 3)?)?;
		let native = quest_sys::get_qureg_amps(
			&self.native,
			i64::try_from(start).map_err(|_| Error::Overflow)?,
			i64::try_from(count).map_err(|_| Error::Overflow)?,
		)
		.context("reading amplitudes")?;
		let mut out = reserve_vec(count)?;
		out.extend(native.into_iter().map(|v| Complex64::new(v.re, v.im)));
		Ok(out)
	}
	/// # Errors
	/// Rejects allocation overflow, memory budget exhaustion, or native read failure.
	pub fn snapshot(&self) -> Result<Mat<Complex64>> {
		self.require_determinate()?;
		let _scratch = self.resources().reserve(bytes_for(
			self.dimension().checked_add(4).ok_or(Error::Overflow)?,
			3,
		)?)?;
		let mut out = matrix(self.dimension(), 1)?;
		for offset in (0..self.dimension()).step_by(4096) {
			let count = self
				.dimension()
				.checked_sub(offset)
				.ok_or(Error::Overflow)?
				.min(4096);
			let native = quest_sys::get_qureg_amps(
				&self.native,
				i64::try_from(offset).map_err(|_| Error::Overflow)?,
				i64::try_from(count).map_err(|_| Error::Overflow)?,
			)
			.context("exporting state snapshot")?;
			for (i, value) in native.into_iter().enumerate() {
				out[(offset.checked_add(i).ok_or(Error::Overflow)?, 0)] =
					Complex64::new(value.re, value.im);
			}
		}
		Ok(out)
	}
	/// # Errors
	/// Rejects resource limits or native state transfer failure.
	pub fn to_density(&self) -> Result<Register<'env, DensityMatrix>> {
		self.require_determinate()?;
		let mut density = self.resources().density_matrix(self.count)?;
		quest_sys::init_pure_state(density.pin(), &self.native)
			.context("initializing density from pure state")?;
		Ok(density)
	}
	#[cfg(feature = "ndarray")]
	/// # Errors
	/// Rejects resource limits or native state read failure.
	pub fn to_ndarray(&self) -> Result<ndarray::Array1<Complex64>> {
		Ok(ndarray::Array1::from_vec(
			self.amplitudes(0, self.dimension())?,
		))
	}
}
