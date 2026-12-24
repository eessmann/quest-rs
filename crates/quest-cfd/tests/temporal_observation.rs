#![allow(
	clippy::arithmetic_side_effects,
	clippy::indexing_slicing,
	clippy::suboptimal_flops,
	clippy::panic_in_result_fn,
	reason = "Independent low-degree interpolation identities use bounded fixture indices and explicit test assertions"
)]
use quest_cfd::{
	CfdError,
	histories::temporal_layout::{TemporalGrid, TemporalOrder},
	readout::coordinate_values::StoredAmplitudes,
	readout::temporal_observation::{TemporalInterpolation, TemporalInterpolationLimits},
};
use quest_numerics::Complex64;
use std::cell::RefCell;
mod support;
use support::{TestRecipe, layout};
/// A whole DG1 history of two coordinates over two slabs: 2 slabs, 2 nodes, 2 coordinates.
fn history(coefficients: [f64; 8]) -> [Complex64; 8] {
	coefficients.map(|x| Complex64::new(x, 0.))
}
#[test]
fn interpolation_preserves_complex_interference_and_quadratic_time_dependence()
-> Result<(), CfdError> {
	let dg1 = layout(2, &TemporalGrid::new(2., 2, TemporalOrder::Dg1)?)?;
	let t = TemporalInterpolation::new(
		dg1.interpolation(0, 0.5)?,
		TemporalInterpolationLimits::default(),
	)?;
	let opposite = history([1., 0., -1., 0., 0., 0., 0., 0.]);
	let zero = t.amplitude(0, &StoredAmplitudes::new(&opposite))?;
	assert!(
		zero.norm() < 1e-15,
		"opposite amplitudes cancel; averaging probabilities is wrong"
	);
	let mut quadrature = history([1., 0., 0., 0., 0., 0., 0., 0.]);
	quadrature[2] = Complex64::new(0., 1.);
	let complex = t.amplitude(0, &StoredAmplitudes::new(&quadrature))?;
	assert!((complex.norm_sqr() - 0.5).abs() < 1e-15);
	let dg2 = layout(2, &TemporalGrid::new(2., 2, TemporalOrder::Dg2)?)?;
	let t = TemporalInterpolation::new(
		dg2.interpolation(1, 0.25)?,
		TemporalInterpolationLimits::default(),
	)?;
	let queried = RefCell::new(Vec::new());
	let quadratic = TestRecipe::new(12, |index| {
		queried.borrow_mut().push(index);
		let time = match index {
			7 => 1.,
			9 => 1.5,
			11 => 2.,
			_ => return Err(CfdError::InvalidInput("unexpected time coefficient")),
		};
		Ok(Complex64::new(time * time, time))
	});
	let a = t.amplitude(1, &quadratic)?;
	assert_eq!(*queried.borrow(), [7, 9, 11]);
	assert!((a - Complex64::new(1.5625, 1.25)).norm() < 1e-14);
	Ok(())
}
#[test]
fn shared_boundary_keeps_both_dg_traces_and_admits_before_queries() -> Result<(), CfdError> {
	let dg1 = layout(2, &TemporalGrid::new(2., 2, TemporalOrder::Dg1)?)?;
	let left = TemporalInterpolation::new(
		dg1.interpolation(0, 1.)?,
		TemporalInterpolationLimits::default(),
	)?;
	let right = TemporalInterpolation::new(
		dg1.interpolation(1, 0.)?,
		TemporalInterpolationLimits::default(),
	)?;
	// The first slab's right trace is 11 and the second slab's left trace is 22.
	let traces = history([0., 0., 11., 0., 22., 0., 0., 0.]);
	let traces = StoredAmplitudes::new(&traces);
	assert!((left.amplitude(0, &traces)?.re - 11.).abs() < 1e-15);
	assert!((right.amplitude(0, &traces)?.re - 22.).abs() < 1e-15);
	let counted = TestRecipe::new(8, |_| Ok(Complex64::new(0., 0.)));
	assert!(left.amplitude(2, &counted).is_err());
	assert_eq!(counted.queries(), 0);
	assert!(
		TemporalInterpolation::new(
			dg1.interpolation(0, 0.5)?,
			TemporalInterpolationLimits {
				max_query_work: 0,
				..Default::default()
			}
		)
		.is_err()
	);
	assert!(
		left.amplitude(0, &StoredAmplitudes::new(&history([f64::NAN; 8])))
			.is_err()
	);
	Ok(())
}
