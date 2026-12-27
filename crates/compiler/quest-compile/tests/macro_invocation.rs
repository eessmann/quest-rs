#![cfg(feature = "macros")]
use googletest::prelude::*;
use proptest::{
	prelude::*,
	test_runner::{Config, RngAlgorithm, TestRng, TestRunner},
};
use quest_compile::language::semantic::CompileLimits;
use quest_compile::{
	__macro_support::invoke, Angle, Gate, MatrixPolicy, Numerical, NumericalOperator,
	QuantumRegionBuilder, Routine, Unitary,
};

#[gtest]
fn a_unitary_accepts_adjoint_inverse_and_signed_powers() -> Result<()> {
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	builder.gate(Gate::H, &[builder.qubit(0)?], &[])?;
	let handle = Routine::<Unitary>::from_region(&builder.finish()?, CompileLimits::default())?;
	let invocation = invoke! {
		routine step[1] = ${handle};
		qubit routine;
		input int n;
		adjoint @ step routine;
		pow(n) @ inv @ step routine;
	}?;
	let owner = invocation.verified();
	verify_eq!(owner.call_frames(owner.program().entry), Some(2))
}

#[gtest]
fn mixed_captures_keep_rust_order_hygiene_and_scalar_identity() -> Result<()> {
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	let id = builder.parameter("theta")?;
	builder.global_phase(Angle::parameter(id)?, &[])?;
	let pulse = Routine::<Unitary>::from_region(&builder.finish()?, CompileLimits::default())?;
	let mut runner = TestRunner::new_with_rng(
		Config {
			cases: 48,
			failure_persistence: None,
			..Config::default()
		},
		TestRng::deterministic_rng(RngAlgorithm::ChaCha),
	);
	let cases = (
		prop_oneof![Just(-0.0_f64), -10.0_f64..10.0],
		-9i16..=9,
		1i16..=8,
	);
	let result = runner.run(&cases, |(value, n, d)| {
		let mut visits = Vec::new();
		let __arguments = value;
		let __captures = pulse.clone();
		let __exact = Angle::pi(n.into(), d.into())?;
		let __value = __exact.clone();
		let invocation = invoke! {
			if (false) { float dead = ${{ visits.push(1); __arguments }}; }
			routine turn(theta)[1] = ${{ visits.push(2); __captures }};
			qubit q;
			turn(${{ visits.push(3); __value }}) q;
			routine again(theta)[1] = ${{ visits.push(4); pulse.clone() }};
			again(${{ visits.push(5); __exact.clone() }}) q;
		}?;
		prop_assert_eq!(visits, [1, 2, 3, 4, 5]);
		let source = invocation.original();
		for (position, key) in [Some(0), None, Some(1), None, Some(2), None]
			.into_iter()
			.enumerate()
		{
			prop_assert_eq!(source.scalar_index(position), key);
		}
		let captures = invocation.verified().captures();
		prop_assert_eq!(captures.scalars.len(), 3);
		prop_assert_eq!(
			captures
				.scalars
				.first()
				.ok_or_else(|| TestCaseError::fail("missing float"))?
				.to_f64()?
				.to_bits(),
			value.to_bits()
		);
		prop_assert_eq!(captures.exact.len(), 2);
		prop_assert_eq!(captures.exact.get(&1), Some(&__exact));
		prop_assert_eq!(captures.exact.get(&2), Some(&__exact));
		Ok(())
	});
	expect_true!(result.is_ok(), "{result:?}");
	Ok(())
}

#[gtest]
fn a_failed_binding_between_distinct_successes_keeps_the_original_sources_and_values() -> Result<()>
{
	let policy = MatrixPolicy::default();
	let matrix = |flip: bool| {
		NumericalOperator::from_fn(2, policy, |i, j| f64::from((i != j) == flip).into())
	};
	let make = |operator, width, has_angle| -> Result<Routine<Numerical>> {
		let mut builder = QuantumRegionBuilder::new(width, 0)?;
		if has_angle {
			let theta = builder.parameter("theta")?;
			builder.global_phase(Angle::parameter(theta)?, &[])?;
		}
		builder.numerical(operator, &[builder.qubit(0)?], &[])?;
		Ok(Routine::<Numerical>::from_region(
			&builder.finish()?,
			0.0,
			policy,
			CompileLimits::default(),
		)?)
	};
	let at_one_site = |handle, angle: f64| {
		invoke! {
			routine pulse(theta)[1] = ${handle};
			gate wrap(t) q { pow(2) @ pulse(t) q; }
			input uint n;
			qubit[2] q;
			pow(n) @ adjoint @ negctrl @ wrap(${angle}) q[0],q[1];
		}
	};
	let x = matrix(true)?;
	let identity = matrix(false)?;
	let before = at_one_site(make(x.clone(), 1, true)?, -0.0)?;
	for (width, has_angle) in [(2, true), (1, false)] {
		let invalid = make(identity.clone(), width, has_angle)?;
		let error = at_one_site(invalid, 1.0).err().or_fail()?;
		let diagnostic = error.diagnostic().or_fail()?;
		verify_true!(
			diagnostic
				.notes
				.iter()
				.any(|note| note.contains("macro_invocation.rs:"))
		)?;
	}
	let after = at_one_site(make(identity.clone(), 1, true)?, 0.25)?;
	verify_ne!(before.verified().snapshot(), after.verified().snapshot())?;
	for (bound, expected, angle) in [(before, x, -0.0_f64), (after, identity, 0.25)] {
		let checked = bound.verified();
		verify_true!(checked.requirements().matrix())?;
		let (_, retained, _) = checked.reachable_matrices().next().or_fail()?;
		verify_eq!(retained.storage(), expected.storage())?;
		let value = checked.captures().scalars.first().or_fail()?.to_f64()?;
		verify_eq!(value.to_bits(), angle.to_bits())?;
	}
	Ok(())
}

#[gtest]
fn routine_as_a_gate_name_remains_a_call_inside_a_procedure() -> Result<()> {
	let invocation = invoke! {
		gate routine a { x a; }
		def apply(qubit a) { routine a; }
		qubit q;
		apply(q);
	}?;
	let owner = invocation.verified();
	verify_eq!(owner.call_frames(owner.program().entry), Some(3))
}

#[derive(Default)]
struct Rotations(Vec<u64>);

impl quest_compile::language::vm::QuantumBackend for Rotations {
	type Error = std::io::Error;

	fn apply_gate(
		&mut self,
		request: quest_compile::language::vm::GateRequest<'_>,
	) -> std::io::Result<()> {
		let [angle] = request.parameters else {
			return Err(std::io::Error::other("expected one angle"));
		};
		if request.gate != quest_compile::language::GateKind::Rz
			|| request.targets != [0]
			|| request.inverse
			|| !request.controls.is_empty()
		{
			return Err(std::io::Error::other("expected rz on the first qubit"));
		}
		self.0.push(angle.to_bits());
		Ok(())
	}
	fn measure(&mut self, _: usize) -> std::io::Result<bool> {
		Err(std::io::Error::other("unexpected measurement"))
	}
	fn reset(&mut self, _: usize) -> std::io::Result<()> {
		Err(std::io::Error::other("unexpected reset"))
	}
	fn barrier(&mut self, _: &[usize]) -> std::io::Result<()> {
		Err(std::io::Error::other("unexpected barrier"))
	}
}

#[gtest]
fn one_binding_reuses_dispatch_across_inputs_but_never_after_rebinding() -> Result<()> {
	use quest_compile::language::{
		classical::ScalarValue,
		vm::{ClassicalValue, InterpreterLimits, RunInputs, RuntimeCause, direct},
	};

	let pulse = |width| -> Result<_> {
		let mut builder = QuantumRegionBuilder::new(width, 0)?;
		let theta = builder.parameter("theta")?;
		builder.gate(
			Gate::Rz(Angle::parameter(theta)?),
			&[builder.qubit(0)?],
			&[],
		)?;
		Ok(Routine::<Unitary>::from_region(
			&builder.finish()?,
			CompileLimits::default(),
		)?)
	};
	let bind = |handle, angle: f64| {
		invoke! {
			routine pulse(theta)[1] = ${handle};
			input bool enabled;
			qubit q;
			if (enabled) { pulse(${angle}) q; }
		}
	};
	let limits = InterpreterLimits::default();
	let first = bind(pulse(1)?, -0.0)?;
	let entry = first.verified().runnable().or_fail()?;
	let dispatch = direct::prepared::prepare_dispatch(entry, limits)?;
	let clone = first.clone();
	let second_entry = clone.verified().runnable().or_fail()?;
	verify_true!(bind(pulse(2)?, 1.5).is_err())?;
	let next = bind(pulse(1)?, 0.625)?;
	let next_entry = next.verified().runnable().or_fail()?;
	let next_dispatch = direct::prepared::prepare_dispatch(next_entry, limits)?;
	for enabled in [true, false] {
		let mut inputs = RunInputs::default();
		inputs.insert(
			"enabled",
			ClassicalValue::Scalar(ScalarValue::boolean(enabled)),
		)?;
		let mut stale = Rotations::default();
		let error =
			direct::run_prepared(next_entry, &dispatch, &mut stale, &inputs, limits).unwrap_err();
		verify_true!(matches!(
			error.cause,
			RuntimeCause::InvalidVerifiedProgram(_)
		))?;
		verify_true!(stale.0.is_empty())?;
		for (run, prepared, angle) in [
			(second_entry, &dispatch, -0.0_f64),
			(next_entry, &next_dispatch, 0.625),
		] {
			let mut plain = Rotations::default();
			let mut replay = Rotations::default();
			let output = direct::run(run, &mut plain, &inputs, limits)?;
			verify_eq!(
				direct::run_prepared(run, prepared, &mut replay, &inputs, limits)?,
				output
			)?;
			let expected: Vec<_> = enabled.then_some(angle.to_bits()).into_iter().collect();
			verify_eq!(plain.0, expected)?;
			verify_eq!(replay.0, expected)?;
		}
	}
	Ok(())
}

#[gtest]
fn a_shared_nested_import_keeps_its_original_call_location() -> Result<()> {
	use quest_compile::language::vm::{InterpreterLimits, RunInputs, RuntimeCause, direct};

	let leaf = invoke! {
		gate divide(t) a { rz(1.0 / t) a; }
	}?;
	let row = leaf
		.verified()
		.program()
		.routines
		.iter()
		.find(|row| row.name == "divide")
		.or_fail()?;
	let import = leaf.original().routine::<Unitary>(row.id)?;
	let wrap = || {
		invoke! {
			routine base(t)[1] = ${import.clone()};
			gate outer(t) a { base(t) a; }
		}
	};
	let parent = || -> Result<_> {
		let parent = wrap()?;
		let row = parent
			.verified()
			.program()
			.routines
			.iter()
			.find(|row| row.name == "outer")
			.or_fail()?;
		Ok(parent.original().routine::<Unitary>(row.id)?)
	};
	let left = parent()?;
	let right = parent()?;
	let caller = invoke! {
		routine left(t)[1] = ${left};
		routine unused(t)[1] = ${import.clone()};
		routine right(t)[1] = ${right};
		routine same(t)[1] = ${import};
		qubit q;
		left(2.0) q;
		right(0.0) q;
	}?;
	let original = caller.original();
	let [first, unused, other, alias] = original.declarations() else {
		return fail!("the four source declarations must all resolve");
	};
	verify_ne!(first, other)?;
	verify_eq!(unused, alias)?;
	let entry = caller.verified().runnable().or_fail()?;
	let limits = InterpreterLimits::default();
	let dispatch = direct::prepared::prepare_dispatch(entry, limits)?;
	verify_eq!(dispatch.gates().count(), 1)?;
	for prepared in [false, true] {
		let mut backend = Rotations::default();
		let inputs = RunInputs::default();
		let error = if prepared {
			direct::run_prepared(entry, &dispatch, &mut backend, &inputs, limits)
		} else {
			direct::run(entry, &mut backend, &inputs, limits)
		}
		.unwrap_err();
		verify_true!(matches!(error.cause, RuntimeCause::Value(_)))?;
		let span = *error.span.as_deref().or_fail()?;
		let (snapshot, source) = original.source_origin(span.source()).or_fail()?;
		verify_eq!(snapshot, Some(leaf.verified().snapshot()))?;
		verify_true!(
			caller
				.locations()
				.iter()
				.all(|location| location.span.source() != span.source())
		)?;
		let old = leaf
			.locations()
			.iter()
			.find(|loc| loc.span.source() == source && loc.span.range() == span.range())
			.or_fail()?;
		let diagnostic = caller.diagnostic(&error);
		let expected = format!("{}:{}:{}", old.file, old.line, old.column);
		verify_true!(diagnostic.notes.iter().any(|note| note.contains(&expected)))?;
	}
	Ok(())
}

#[gtest]
fn diagnostics_identify_the_correct_file_when_independent_imports_share_a_source_id() -> Result<()>
{
	use quest_compile::{
		__macro_support::{Arguments, Template},
		language::{
			SourceId, SourceMap, SourceSnapshot,
			classical::ScalarValue,
			syntax,
			vm::{ClassicalValue, InterpreterLimits, RunInputs, RuntimeCause, direct},
		},
	};

	let exercise = |id| -> Result<()> {
		let id = SourceId::new(id);
		let definition = |name| -> Result<_> {
			let snapshot = SourceSnapshot::new(id, name, "gate divide(t) a { rz(1.0 / t) a; }");
			let tokens = syntax::lex(&snapshot, syntax::ParseLimits::default())?;
			let input = Template::load(
				&tokens,
				SourceMap::try_from(vec![snapshot.clone()])?,
				vec![],
			)?;
			let owner = input.invoke(Arguments::new(0, 0)?)?;
			let source = owner.original();
			verify_eq!(source.sources().get(id), Some(&snapshot))?;
			let row = source
				.verified()
				.program()
				.routines
				.iter()
				.find(|row| row.name == "divide")
				.or_fail()?;
			Ok((
				source.verified().snapshot(),
				source.routine::<Unitary>(row.id)?,
			))
		};
		let (first, left) = definition("left.qasm")?;
		let (second, right) = definition("right.qasm")?;
		let caller = invoke! {
			routine left(t)[1] = ${left};
			routine right(t)[1] = ${right};
			input bool first;
			qubit q;
			if (first) { left(0.0) q; } else { right(0.0) q; }
		}?;
		let entry = caller.verified().runnable().or_fail()?;
		let limits = InterpreterLimits::default();
		let dispatch = direct::prepared::prepare_dispatch(entry, limits)?;
		for (flag, origin, name) in [(true, first, "left.qasm"), (false, second, "right.qasm")] {
			let mut inputs = RunInputs::default();
			inputs.insert("first", ClassicalValue::Scalar(ScalarValue::boolean(flag)))?;
			let error =
				direct::run_prepared(entry, &dispatch, &mut Rotations::default(), &inputs, limits)
					.unwrap_err();
			verify_true!(matches!(error.cause, RuntimeCause::Value(_)))?;
			let emitted = error.span.as_deref().or_fail()?.source();
			verify_eq!(
				caller.original().source_origin(emitted),
				Some((Some(origin), id))
			)?;
			let diagnostic = caller.diagnostic(&error);
			diagnostic.validate_sources()?;
			verify_eq!(diagnostic.sources.get(id).or_fail()?.name(), name)?;
			let span = diagnostic.labels.first().or_fail()?.span;
			// The parser locates binary expressions at their left operand.
			verify_eq!(diagnostic.sources.slice(span)?, "1.0")?;
		}
		Ok(())
	};

	let mut runner = TestRunner::new_with_rng(
		Config {
			cases: 24,
			failure_persistence: None,
			..Config::default()
		},
		TestRng::deterministic_rng(RngAlgorithm::ChaCha),
	);
	runner.run(&prop_oneof![0..=4u64, any::<u64>()], |id| {
		exercise(id).map_err(|error| TestCaseError::fail(error.to_string()))
	})?;
	Ok(())
}
