//! Numeric identity across binding, export and fresh admission.
use super::*;

#[gtest]
fn signed_builder_literals_preserve_the_extreme_integer_and_negative_zero() -> Result<()> {
	use crate::{SourceMap, semantic::builder::Builder, vm::ClassicalValue};
	let mut b = Builder::new()?;
	b.output("minus", &b.integer::<64>(i64::MIN.into())?)?;
	b.output("zero", &b.floating::<64>(-0.0)?)?;
	let (files, limits) = Files::new(SourceMap::default(), vec![], CompileLimits::default())?;
	let original = Invocation::structured(b, &Captures::default(), &files, limits)?;
	let fresh = reimport(&original.export_source(ExportLimits::default())?)?;
	for owner in [&original, &fresh] {
		let mut state = Vector::new(0, 0, 73);
		let result = direct::run(
			owner.verified().runnable().or_fail()?,
			&mut state,
			&RunInputs::default(),
			InterpreterLimits::default(),
		)?;
		let Some(ClassicalValue::Scalar(minus)) = result.outputs.get("minus") else {
			return fail!("missing integer");
		};
		let Some(ClassicalValue::Scalar(zero)) = result.outputs.get("zero") else {
			return fail!("missing float");
		};
		verify_eq!(minus.raw_bits()?, 1_u64 << 63)?;
		verify_eq!(zero.to_f64()?.to_bits(), (-0.0_f64).to_bits())?;
	}
	Ok(())
}

#[gtest]
fn scalar_bits_survive_a_failed_link_and_a_fresh_binding() -> Result<()> {
	use crate::vm::ClassicalValue;
	let (input, files) =
		template("input float other; output float answer=capture_0; output float actual=other;")?;
	let mut owners = Vec::new();
	for value in [
		-0.0,
		0.0,
		f64::from_bits(1),
		-f64::from_bits(1),
		f64::MAX,
		f64::MIN,
		42.0,
	] {
		owners.push((value, input.invoke(&captures(value)?, &[], &files)?));
		verify_true!(input.invoke(&Captures::default(), &[], &files).is_err())?;
	}
	drop(input);
	for (value, owner) in owners {
		let fresh = reimport(&owner.export_source(ExportLimits::default())?)?;
		for source in [&owner, &fresh] {
			let entry = source.verified().runnable().or_fail()?;
			let limits = InterpreterLimits::default();
			let dispatch = prepare_dispatch(entry, limits)?;
			for other in [0.5, -0.25] {
				let mut inputs = RunInputs::default();
				inputs.insert(
					"other",
					ClassicalValue::Scalar(ScalarValue::floating(FloatWidth::F64, other)?),
				)?;
				let mut state = Vector::new(0, 0, 73);
				let result = direct::run_prepared(entry, &dispatch, &mut state, &inputs, limits)?;
				for (key, bits) in [("answer", value.to_bits()), ("actual", other.to_bits())] {
					let Some(ClassicalValue::Scalar(x)) = result.outputs.get(key) else {
						return fail!("missing float");
					};
					verify_eq!(x.to_f64()?.to_bits(), bits)?;
				}
			}
		}
	}
	Ok(())
}
