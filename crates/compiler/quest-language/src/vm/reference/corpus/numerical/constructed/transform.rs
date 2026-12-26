//! The deterministic dense oracle family in `runtime/tests/qsvt_two_branch.rs`.
use super::*;
use proptest::{
	prelude::RngExt,
	test_runner::{RngAlgorithm, TestRng},
};
use quest_qsp::{PhaseSequence, WxImaginaryU00};
use quest_qsvt::{
	NumericalPolicy,
	encoding::{EncodingBuilder, Left, LogicalSpace, OperandLayout, Right},
	transform::TransformBuilder,
};
use std::f64::consts::{FRAC_1_SQRT_2, FRAC_PI_2, FRAC_PI_4, PI};

pub(super) fn programs() -> Result<Cases> {
	let mut programs = Vec::new();
	let p = NumericalPolicy::default();
	let mut rng = TestRng::deterministic_rng(RngAlgorithm::ChaCha);
	let basis = faer::mat![[C::new(FRAC_1_SQRT_2, 0.)], [C::new(0., FRAC_1_SQRT_2)]];
	for left in [
		LogicalSpace::<Left>::coordinates(2, &[1], p)?,
		LogicalSpace::from_isometry(basis.as_ref(), p)?,
	] {
		for degree in [0usize, 1, 2, 3, 4, 5, 6, 7, 8, 9, 50, 51] {
			let (sin, cos) = rng.random_range(0.1_f64..1.5).sin_cos();
			let a = C::from_polar(sin, rng.random_range(-PI..PI));
			let b = C::from_polar(cos, rng.random_range(-PI..PI));
			let mut body = Region::new(1, 0)?;
			body.numerical(
				op(faer::mat![[a, C::new(-b.re, b.im)], [b, a.conj()]])?,
				&[body.qubit(0)?],
				&[],
			)?;
			let encoding = EncodingBuilder::new()
				.oracle(freeze(body)?)
				.left(left.clone())
				.right(LogicalSpace::<Right>::coordinates(2, &[0], p)?)
				.normalization(1.)?
				.build()?;
			let wx = (0..=degree)
				.map(|j| {
					rng.random_range(-2.0_f64..2.0)
						+ if degree != 0 && (j == 0 || j == degree) {
							FRAC_PI_4
						} else {
							FRAC_PI_2
						}
				})
				.collect();
			let transform = TransformBuilder::new()
				.encoding(encoding)
				.operands(OperandLayout::new(2, vec![0], 1, None)?)
				.standard(PhaseSequence::<WxImaginaryU00>::builder(wx).build()?)
				.build()?;
			let body = OracleFragment::builder(transform.main().clone())
				.matrix_tolerance(1e-12)?
				.build()?;
			for fragment in [body.clone(), body.adjoint()] {
				for sign in [None, Some(Zero), Some(One)] {
					let mut b = Region::new(5, 0)?;
					let control = b.qubit(0)?;
					b.oracle(
						&fragment,
						&[b.qubit(3)?, b.qubit(4)?],
						sign.map(|s| Control::new(control, s)).as_slice(),
					)?;
					programs.push(("qsvt", direct(b)?));
				}
			}
		}
	}
	Ok(programs)
}
