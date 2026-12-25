//! Native Kraus and density-matrix reset channel materialization.
use crate::{Complex64, Error, Result, error::BackendResult, values::reserve_vec};
use cxx::UniquePtr;

pub fn prepare_kraus(
	kraus: &[quest_compile::NumericalOperator],
) -> Result<UniquePtr<quest_sys::KrausMap>> {
	let dim = kraus
		.first()
		.ok_or(Error::Value("empty Kraus channel"))?
		.dimension()
		.max(2);
	let mut values = reserve_vec(
		dim.checked_mul(dim)
			.and_then(|n| n.checked_mul(kraus.len()))
			.ok_or(Error::Overflow)?,
	)?;
	for matrix in kraus {
		for r in 0..dim {
			for c in 0..dim {
				let v = if matrix.dimension() == 1 {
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
	let mut map = quest_sys::create_kraus_map(
		i32::try_from(dim.ilog2()).map_err(|_| Error::Overflow)?,
		i32::try_from(kraus.len()).map_err(|_| Error::Overflow)?,
	)
	.context("allocating Kraus channel")?;
	quest_sys::set_kraus_map_flat(
		map.pin_mut(),
		&values,
		i32::try_from(kraus.len()).map_err(|_| Error::Overflow)?,
		i64::try_from(dim).map_err(|_| Error::Overflow)?,
	)
	.context("transferring Kraus channel")?;
	Ok(map)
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
