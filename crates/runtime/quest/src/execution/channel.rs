//! Native Kraus and density-matrix reset channel materialization.
use crate::{Complex64, Error, Result, error::BackendResult, values::matrix_buffer};
use cxx::UniquePtr;

/// Host transfers, including scalar embedding and checked native dimensions.
/// No fallible Rust work remains after collective commitment.
pub struct ChannelUpload {
	values: Vec<quest_sys::QuestComplex>,
	qubits: i32,
	count: i32,
	dimension: i64,
}

impl ChannelUpload {
	pub(crate) fn new(channel: &quest_compile::KrausChannel) -> Result<Self> {
		let kraus = channel.operators();
		let dim = channel.dimension().max(2);
		let count = i32::try_from(kraus.len()).map_err(|_| Error::Overflow)?;
		let qubits = i32::try_from(dim.ilog2()).map_err(|_| Error::Overflow)?;
		let dimension = i64::try_from(dim).map_err(|_| Error::Overflow)?;
		let mut values = matrix_buffer(
			dim.checked_mul(dim)
				.and_then(|n| n.checked_mul(kraus.len()))
				.ok_or(Error::Overflow)?,
		)?;
		for matrix in kraus {
			for r in 0..dim {
				for c in 0..dim {
					let v = if channel.dimension() == 1 {
						if r == c {
							matrix.view()[(0, 0)]
						} else {
							Complex64::new(0., 0.)
						}
					} else {
						matrix.view()[(r, c)]
					};
					values.push(quest_sys::QuestComplex { re: v.re, im: v.im });
				}
			}
		}

		Ok(Self {
			values,
			qubits,
			count,
			dimension,
		})
	}

	pub(crate) fn materialize(self) -> Result<UniquePtr<quest_sys::KrausMap>> {
		let mut map = quest_sys::create_kraus_map(self.qubits, self.count)
			.context("allocating Kraus channel")?;
		quest_sys::set_kraus_map_flat(map.pin_mut(), &self.values, self.count, self.dimension)
			.context("transferring Kraus channel")?;
		Ok(map)
	}
}

pub fn reset_channel() -> Result<UniquePtr<quest_sys::KrausMap>> {
	let zero = quest_sys::QuestComplex { re: 0., im: 0. };
	let one = quest_sys::QuestComplex { re: 1., im: 0. };
	let mut map = quest_sys::create_kraus_map(1, 2).context("allocating density reset channel")?;
	quest_sys::set_kraus_map_flat(
		map.pin_mut(),
		&[one, zero, zero, zero, zero, one, zero, zero],
		2,
		2,
	)
	.context("preparing reset channel")?;
	Ok(map)
}
