//! The input positions come from Rust evaluation. Compare the checked calls
//! with a diagonal specified independently of the generated gate requests.
use super::{C, ClassicalValue, CompileLimits, InterpreterLimits, RunInputs, ScalarValue, Vector};
use crate::{
	Angle, Routine, Unitary,
	classical::FloatWidth,
	quantum::{Gate, QuantumRegionBuilder},
	semantic::{
		stored::{encode, load, tests::template},
		template::Argument,
	},
	ssa::Captures,
	vm::{
		RuntimeCause,
		direct::{self, prepared::prepare_dispatch},
	},
};
use googletest::prelude::*;
use std::f64::consts::FRAC_PI_4;

fn turn() -> Result<Routine<Unitary>> {
	let mut body = QuantumRegionBuilder::new(1, 0)?;
	let theta = Angle::parameter(body.parameter("theta")?)?;
	body.global_phase(theta.clone(), &[])?;
	body.gate(Gate::Rz(theta), &[body.qubit(0)?], &[])?;
	Ok(Routine::<Unitary>::from_region(
		&body.finish()?,
		CompileLimits::default(),
	)?)
}

#[gtest]
#[expect(
	clippy::arithmetic_side_effects,
	reason = "Two bounded angles and unit complex factors"
)]
fn relinked_turn_uses_the_new_angle_and_adjoint_without_replacing_an_existing_dispatch()
-> Result<()> {
	let (source, files) = template(
		"if (false) { float unused = capture_0; }
         routine turn(theta)[1] = capture_1;
         gate wrap(t) a { turn(t) a; }
         input bool sign; qubit a; qubit c;
         if (sign) { ctrl @ wrap(capture_2) c,a; } else { negctrl @ wrap(capture_3) c,a; }",
	)?;
	let limits = CompileLimits::default();
	let bytes = encode(&source, &files, limits)?;
	let (restored, files) = load(&bytes, limits)?;
	let angle = Angle::pi(1, 4)?;
	let float = |value| ScalarValue::floating(FloatWidth::F64, value);
	let captures = Captures {
		scalars: [float(-0.)?, float(FRAC_PI_4)?, float(FRAC_PI_4)?].into(),
		exact: [(1, angle.clone()), (2, angle.clone())]
			.into_iter()
			.collect::<std::collections::BTreeMap<_, _>>()
			.into(),
		..Captures::default()
	};
	let first = restored.invoke(&captures, &[Argument::routine(1, turn()?)], &files)?;
	verify_eq!(first.scalar_index(1), None)?;
	verify_eq!(first.scalar_index(2), Some(1))?;
	verify_eq!(first.verified().captures().exact.get(&1), Some(&angle))?;
	verify_eq!(
		first
			.verified()
			.captures()
			.scalars
			.first()
			.or_fail()?
			.to_f64()?
			.to_bits(),
		(-0_f64).to_bits()
	)?;
	let changed = Captures {
		scalars: [float(0.)?, float(0.375)?, float(0.375)?].into(),
		..Captures::default()
	};
	let handle = turn()?.adjoint();
	let stale = Captures {
		exact: captures.exact,
		..changed.clone()
	};
	verify_true!(
		restored
			.invoke(&stale, &[Argument::routine(1, handle.clone())], &files)
			.is_err()
	)?;
	let second = restored.invoke(&changed, &[Argument::routine(1, handle)], &files)?;
	drop(restored);
	let limits = InterpreterLimits::default();
	let first = first.verified().runnable().or_fail()?;
	let second = second.verified().runnable().or_fail()?;
	let mut untouched = Vector::new(2, 3, 51);
	let mut inputs = RunInputs::default();
	inputs.insert("sign", ClassicalValue::Scalar(ScalarValue::boolean(true)))?;
	let wrong = direct::run_prepared(
		second,
		&prepare_dispatch(first, limits)?,
		&mut untouched,
		&inputs,
		limits,
	)
	.err()
	.or_fail()?;
	verify_true!(matches!(
		wrong.cause,
		RuntimeCause::InvalidVerifiedProgram(_)
	))?;
	verify_eq!(untouched.state, [(3, C::ONE)])?;
	for (entry, theta) in [(first, FRAC_PI_4), (second, -0.375)] {
		let dispatch = prepare_dispatch(entry, limits)?;
		for sign in [false, true] {
			let mut inputs = RunInputs::default();
			inputs.insert("sign", ClassicalValue::Scalar(ScalarValue::boolean(sign)))?;
			for basis in 0..4 {
				let mut plain = Vector::new(2, basis, 51);
				let mut replay = plain.clone();
				let output = direct::run(entry, &mut plain, &inputs, limits)?;
				verify_eq!(
					direct::run_prepared(entry, &dispatch, &mut replay, &inputs, limits)?,
					output
				)?;
				let factor = if (basis & 2 != 0) != sign {
					0.
				} else if basis & 1 == 0 {
					0.5
				} else {
					1.5
				};
				for actual in [plain, replay] {
					let &[(wire, amplitude)] = actual.state.as_slice() else {
						return fail!("the diagonal changed basis support");
					};
					verify_eq!(wire, basis)?;
					verify_eq!(actual.stream, 51)?;
					// Two trigonometric evaluations and one complex multiplication.
					verify_lt!((amplitude - C::cis(theta * factor)).norm(), 2e-15)?;
				}
			}
		}
	}
	Ok(())
}
