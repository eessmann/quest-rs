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
	use quest_compile::language::{
		classical::{ScalarValue, Width},
		vm::{ClassicalValue, InterpreterLimits, RunInputs, direct},
	};

	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	builder.gate(Gate::Rz(Angle::pi(1, 4)?), &[builder.qubit(0)?], &[])?;
	let handle = Routine::<Unitary>::from_region(&builder.finish()?, CompileLimits::default())?;
	let invocation = invoke! {
		routine step[1] = ${handle};
		qubit routine;
		input int n;
		adjoint @ step routine;
		pow(n) @ inv @ step routine;
	}?;
	let owner = invocation.verified();
	verify_eq!(owner.call_frames(owner.program().entry), Some(2))?;
	let entry = owner.runnable().or_fail()?;
	let limits = InterpreterLimits::default();
	let dispatch = direct::prepared::prepare_dispatch(entry, limits)?;
	let angle = std::f64::consts::FRAC_PI_4;
	for (n, expected) in [
		(-2, vec![-angle, angle, angle]),
		(0, vec![-angle]),
		(1, vec![-angle, -angle]),
	] {
		let mut inputs = RunInputs::default();
		inputs.insert(
			"n",
			ClassicalValue::Scalar(ScalarValue::signed(Width::new(64)?, n)?),
		)?;
		let mut plain = Rotations::default();
		let mut replay = Rotations::default();
		let output = direct::run(entry, &mut plain, &inputs, limits)?;
		verify_eq!(
			direct::run_prepared(entry, &dispatch, &mut replay, &inputs, limits)?,
			output
		)?;
		let bits = expected.into_iter().map(f64::to_bits).collect::<Vec<_>>();
		verify_eq!(plain.0, bits)?;
		verify_eq!(replay.0, bits)?;
	}
	Ok(())
}

mod numerical {
	use super::*;
	use num_complex::Complex64 as C;
	use quest_compile::language::{
		GateKind,
		classical::{ScalarValue, Width},
		vm::{
			ClassicalValue, GateRequest, InterpreterLimits, MatrixHandler, QuantumBackend,
			QuantumControl, RunInputs, RuntimeCause, direct,
		},
	};
	use std::io;

	const CONTROL: [QuantumControl; 1] = [QuantumControl {
		qubit: 0,
		positive: false,
	}];

	struct Columns([[C; 4]; 4]);

	impl Columns {
		fn identity() -> Self {
			Self(std::array::from_fn(|j| {
				std::array::from_fn(|i| if i == j { C::ONE } else { C::ZERO })
			}))
		}
	}

	#[expect(
		clippy::arithmetic_side_effects,
		reason = "complex amplitudes have unit norm or less"
	)]
	impl QuantumBackend for Columns {
		type Error = io::Error;
		const MATRIX: Option<MatrixHandler<Self>> = Some(|columns, request| {
			if request.targets != [1] || request.controls != CONTROL || !request.adjoint {
				return Err(io::Error::other(
					"expected a negative control on the matrix adjoint",
				));
			}
			let matrix = request.matrix.view();
			for [a, _, b, _] in &mut columns.0 {
				(*a, *b) = (
					matrix[(0, 0)].conj() * *a + matrix[(1, 0)].conj() * *b,
					matrix[(0, 1)].conj() * *a + matrix[(1, 1)].conj() * *b,
				);
			}
			Ok(())
		});

		fn apply_gate(&mut self, request: GateRequest<'_>) -> io::Result<()> {
			let [theta] = request.parameters else {
				return Err(io::Error::other("expected one angle"));
			};
			if request.gate != GateKind::GlobalPhase
				|| !request.targets.is_empty()
				|| request.controls != CONTROL
				|| !request.inverse
			{
				return Err(io::Error::other(
					"expected a negative control on the inverse phase",
				));
			}
			let factor = C::cis(-*theta);
			for [a, _, b, _] in &mut self.0 {
				*a *= factor;
				*b *= factor;
			}
			Ok(())
		}
		fn measure(&mut self, _: usize) -> io::Result<bool> {
			Err(io::Error::other("unexpected measurement"))
		}
		fn reset(&mut self, _: usize) -> io::Result<()> {
			Err(io::Error::other("unexpected reset"))
		}
		fn barrier(&mut self, _: &[usize]) -> io::Result<()> {
			Err(io::Error::other("unexpected barrier"))
		}
	}

	#[gtest]
	#[expect(
		clippy::arithmetic_side_effects,
		reason = "unit phases and a maximum of three repetitions"
	)]
	fn unsigned_powers_preserve_the_controlled_adjoint_and_charge_each_leaf() -> Result<()> {
		let policy = MatrixPolicy::default();
		let matrix = NumericalOperator::from_fn(2, policy, |i, j| match (i, j) {
			(0, 1) => C::I,
			(1, 0) => C::ONE,
			_ => C::ZERO,
		})?;
		let mut builder = QuantumRegionBuilder::new(1, 0)?;
		let theta = builder.parameter("theta")?;
		builder.global_phase(Angle::parameter(theta)?, &[])?;
		builder.numerical(matrix, &[builder.qubit(0)?], &[])?;
		let pulse = Routine::<Numerical>::from_region(
			&builder.finish()?,
			0.0,
			policy,
			CompileLimits::default(),
		)?;
		let angle = Angle::pi(1, 4)?;
		let program = invoke! {
			routine pulse(theta)[1] = ${pulse};
			gate wrap(t) a { pulse(t) a; }
			input uint[8] n;
			qubit c;
			qubit target;
			pow(n) @ adjoint @ negctrl @ wrap(${angle}) c, target;
		}?;
		let entry = program.verified().runnable().or_fail()?;
		let dispatch = direct::prepared::prepare_dispatch(entry, InterpreterLimits::default())?;
		// On the active sector the adjoint swaps the target with phases
		// -3π/4 and -π/4. Squaring therefore gives exactly -I.
		let scale = std::f64::consts::FRAC_1_SQRT_2;
		let left = C::new(-scale, -scale);
		let right = C::new(scale, -scale);
		let (zero, one) = (C::ZERO, C::ONE);
		for (n, [m00, m10, m01, m11]) in [
			(0_u8, [one, zero, zero, one]),
			(1, [zero, left, right, zero]),
			(2, [-one, zero, zero, -one]),
			(3, [zero, -left, -right, zero]),
		] {
			let expected = [
				[m00, zero, m10, zero],
				[zero, one, zero, zero],
				[m01, zero, m11, zero],
				[zero, zero, zero, one],
			];
			let mut inputs = RunInputs::default();
			inputs.insert(
				"n",
				ClassicalValue::Scalar(ScalarValue::unsigned(Width::new(8)?, n.into())?),
			)?;
			// The caller takes 9 steps. The source gate charges its frame,
			// block, angle load, call, two dispatches and return. The Rust
			// routine binds its frame, phase and matrix once before replay.
			let steps = 9 + 7 + 3 + 2 * usize::from(n);
			for prepared in [false, true] {
				let run = |columns: &mut Columns, steps| {
					let limits = InterpreterLimits {
						steps,
						..InterpreterLimits::default()
					};
					if prepared {
						direct::run_prepared(entry, &dispatch, columns, &inputs, limits)
					} else {
						direct::run(entry, columns, &inputs, limits)
					}
				};
				let mut action = Columns::identity();
				let output = run(&mut action, steps)?;
				verify_eq!(output.steps, steps)?;
				verify_true!(output.outputs.is_empty())?;
				for (input, (actual, wanted)) in action.0.into_iter().zip(expected).enumerate() {
					for (i, (got, want)) in actual.into_iter().zip(wanted).enumerate() {
						// At most three complex unit products and trig evaluations.
						expect_true!(
							(got - want).norm() <= 1e-14,
							"n={n}, column {input}, row {i}, got {got} vs {want}"
						);
					}
				}
				let error = run(&mut Columns::identity(), steps - 1).unwrap_err();
				verify_true!(matches!(error.cause, RuntimeCause::StepLimit))?;
				verify_eq!(
					(error.completed_measurements, error.completed_resets),
					(0, 0)
				)?;
			}
		}
		Ok(())
	}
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
fn unused_handles_must_match_the_declared_interface_at_the_capture_site() -> Result<()> {
	use quest_compile::language::{DiagnosticCause, Stage, diagnostic::LanguageFailureKind};

	let bind = |unused| {
		invoke! {
			routine pulse(theta)[1] = ${unused};
			qubit q;
			rz(${0.5}) q;
		}
	};
	let handle = |width, angles| -> Result<_> {
		let mut builder = QuantumRegionBuilder::new(width, 0)?;
		for i in 0..angles {
			let id = builder.parameter(format!("theta{i}"))?;
			builder.global_phase(Angle::parameter(id)?, &[])?;
		}
		Ok(Routine::<Unitary>::from_region(
			&builder.finish()?,
			CompileLimits::default(),
		)?)
	};
	let valid = bind(handle(1, 1)?)?;
	for (width, angles) in [(2, 1), (1, 0), (1, 2)] {
		let error = bind(handle(width, angles)?).unwrap_err();
		let diagnostic = error.diagnostic().or_fail()?;
		verify_eq!(diagnostic.stage, Stage::Verification)?;
		verify_true!(matches!(
			diagnostic.cause,
			DiagnosticCause::LanguageFailure {
				kind: LanguageFailureKind::Type,
				..
			}
		))?;
		let span = diagnostic.occurrence.or_fail()?;
		let source = include_str!("macro_invocation.rs");
		verify_true!(
			source
				.get(span.range().start..)
				.or_fail()?
				.starts_with("${unused}")
		)?;
		let location = valid
			.locations()
			.iter()
			.find(|loc| loc.span == span)
			.or_fail()?;
		let expected = format!("macro_invocation.rs:{}:{}", location.line, location.column);
		verify_true!(diagnostic.notes.iter().any(|note| note.contains(&expected)))?;
		verify_that!(
			diagnostic.message,
			contains_substring("expected width 1 and angle count 1")
		)?;
		verify_that!(
			diagnostic.message,
			contains_substring(format!("width {width} and angle count {angles}"))
		)?;
	}
	let recovered = bind(handle(1, 1)?)?;
	verify_ne!(valid.verified().snapshot(), recovered.verified().snapshot())
}

#[gtest]
fn a_retired_declaration_cannot_enter_a_cached_template() -> Result<()> {
	use quest_compile::{
		__macro_support::Template,
		language::{
			SourceId, SourceMap, SourceSnapshot,
			syntax::{self, TokenKind},
		},
	};

	let source = SourceSnapshot::new(SourceId::new(3), "retired.qasm", "oracle step[1] = body;");
	let mut tokens = syntax::lex(&source, syntax::ParseLimits::default())?;
	let capture = tokens
		.iter_mut()
		.find(|token| matches!(&token.kind, TokenKind::Identifier(name) if name == "body"))
		.or_fail()?;
	capture.kind = TokenKind::Capture(0);
	let error = Template::load(&tokens, SourceMap::try_from(vec![source])?, vec![])
		.err()
		.or_fail()?;
	let diagnostic = error.diagnostic().or_fail()?;
	diagnostic.validate_sources()?;
	let span = diagnostic.labels.first().or_fail()?.span;
	verify_eq!(diagnostic.sources.slice(span)?, "oracle")?;
	verify_that!(
		diagnostic.message,
		contains_substring("routine name[width]")
	)
}

#[gtest]
fn routine_and_oracle_remain_ordinary_names_outside_declarations() -> Result<()> {
	use quest_compile::language::vm::{InterpreterLimits, RunInputs, direct};

	let invocation = invoke! {
		gate routine a { rz(0.25) a; }
		gate oracle a { rz(0.5) a; }
		def apply(qubit a) { routine a; oracle a; }
		qubit[1] q;
		apply(q[0]);
		oracle q[0];
		routine q[0];
	}?;
	let owner = invocation.verified();
	verify_eq!(owner.call_frames(owner.program().entry), Some(3))?;
	let assigned = invoke! {
		float oracle;
		array[float, 1] routine;
		oracle = 0.125;
		routine[0] = oracle;
		qubit q;
		rz(routine[0]) q;
	}?;
	let mut angles = Rotations::default();
	for program in [&invocation, &assigned] {
		direct::run(
			program.verified().runnable().or_fail()?,
			&mut angles,
			&RunInputs::default(),
			InterpreterLimits::default(),
		)?;
	}
	verify_eq!(
		angles.0,
		[0.25_f64, 0.5, 0.5, 0.25, 0.125].map(f64::to_bits)
	)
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
			|| !request.controls.is_empty()
		{
			return Err(std::io::Error::other("expected rz on the first qubit"));
		}
		let radians = if request.inverse { -*angle } else { *angle };
		self.0.push(radians.to_bits());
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
