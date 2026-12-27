//! Independent scalar check on all sixteen basis inputs. Only wire two
//! changes, so two complex numbers per input give the complete column.
use super::{BoundGate, Requests, TestCaseError};
use crate::GateAction;
use num_complex::Complex64 as C;
use proptest::prop_assert;

#[expect(
	clippy::arithmetic_side_effects,
	reason = "Small bounded scalar test with at most 30 gates"
)]
fn apply(column: [C; 2], action: &GateAction, targets: &[usize]) -> crate::Result<[C; 2]> {
	let [x, y] = column;
	match (action, targets) {
		(GateAction::GlobalPhase(radians), []) => {
			let factor = C::from_polar(1.0, *radians);
			Ok([factor * x, factor * y])
		}
		(GateAction::Gate(gate @ (BoundGate::Sx | BoundGate::Sxdg)), [2]) => {
			let side = if *gate == BoundGate::Sx { 0.5 } else { -0.5 };
			let a = C::new(0.5, side);
			let b = a.conj();
			Ok([a * x + b * y, b * x + a * y])
		}
		(GateAction::Gate(gate @ (BoundGate::T | BoundGate::Tdg)), [2]) => {
			let side = if *gate == BoundGate::T { 1.0 } else { -1.0 };
			Ok([
				x,
				C::from_polar(1.0, side * std::f64::consts::FRAC_PI_4) * y,
			])
		}
		_ => Err(crate::Error::InvalidId),
	}
}

#[expect(
	clippy::arithmetic_side_effects,
	reason = "Closed two by two formula on at most nine phase turns"
)]
fn expected(input: [C; 2], select: bool, turns: f64) -> [C; 2] {
	let [x, y] = input;
	let phase = C::from_polar(1., turns * 0.125);
	let t = C::from_polar(1., turns * std::f64::consts::FRAC_PI_4);
	if select {
		[phase * x, phase * t * y]
	} else {
		// Evaluate sqrt(X)† diag(1,t) sqrt(X) directly.
		let d = (1. + t) * 0.5;
		let off = (t - 1.) * C::new(0., 0.5);
		[phase * (d * x + off * y), phase * (d * y - off * x)]
	}
}

impl Requests {
	#[expect(
		clippy::arithmetic_side_effects,
		reason = "Finite test amplitudes and bounded phase turns"
	)]
	pub(super) fn check_columns(
		&self,
		outer: [bool; 2],
		adjoint: bool,
		inner: usize,
		repeats: usize,
	) -> std::result::Result<(), TestCaseError> {
		for (sector, leaves) in self.0.iter().enumerate() {
			let input = if sector & 4 == 0 {
				[C::ONE, C::ZERO]
			} else {
				[C::ZERO, C::ONE]
			};
			let actual = leaves.iter().try_fold(input, |column, (action, targets)| {
				apply(column, action, targets)
			})?;
			let active = outer == [sector & 8 != 0, sector & 2 != 0];
			let select = sector & 1 != 0;
			let turns = if !active {
				0
			} else if select {
				repeats
			} else {
				repeats * inner
			};
			let direction = if adjoint { -1. } else { 1. };
			let exact = expected(input, select, direction * f64::from(u32::try_from(turns)?));
			for (left, right) in actual.into_iter().zip(exact) {
				// Allow roundoff over at most 30 primitive applications, with
				// no global phase alignment or normalization.
				prop_assert!(
					(left - right).norm() < 2e-14,
					"column {sector}, {left} vs {right}"
				);
			}
		}
		Ok(())
	}
}
