use super::{Argument, Requirement};
use crate::{
	Routine, SourceId, SourceSnapshot, Unitary,
	quantum::QuantumRegionBuilder,
	routine::Callee,
	semantic::CompileLimits,
	ssa::Captures,
	syntax::{self, ParseLimits, TokenKind},
};
use googletest::prelude::*;

fn tokens(text: &str) -> Result<Vec<syntax::Token>> {
	let source = SourceSnapshot::new(SourceId::new(13), "declarations", text);
	let mut tokens = syntax::lex(&source, ParseLimits::default())?;
	for token in &mut tokens {
		if let TokenKind::Identifier(name) = &token.kind
			&& let Some(index) = name.strip_prefix("capture_")
		{
			token.kind = TokenKind::Capture(index.parse()?);
		}
	}
	Ok(tokens)
}

#[gtest]
fn routine_declarations_accept_positional_angle_names_and_rust_captures() -> Result<()> {
	let input = tokens(
		"routine turn(q0,routine)[2] = capture_0; routine step[1] = capture_1; qubit routine; step routine;",
	)?;
	syntax::parse_tokens(&input, ParseLimits::default())?;
	Ok(())
}

#[gtest]
fn admission_keeps_angle_names_local_to_their_declaration() -> Result<()> {
	let input = tokens(
		"const int width = 1; routine turn(q0)[width] = capture_0; qubit routine; turn(0.25) routine;",
	)?;
	let syntax = syntax::parse_tokens(&input, ParseLimits::default())?;
	super::Unresolved::admit(syntax, CompileLimits::default())?;
	Ok(())
}

#[gtest]
fn moving_a_wire_into_the_angle_list_does_not_satisfy_either_interface() -> Result<()> {
	for call in [
		"turn(0.5,q) r;",
		"turn(0.5,q,r);",
		"ctrl @ turn(0.5,q) c,r;",
		"turn 0.5,q,r;",
	] {
		let input = tokens(&format!(
			"routine turn(theta)[2] = capture_0; qubit q; qubit r; qubit c; {call}"
		))?;
		let syntax = syntax::parse_tokens(&input, ParseLimits::default())?;
		let error = super::Unresolved::admit(syntax, CompileLimits::default())
			.err()
			.or_fail()?;
		verify_eq!(error.kind, crate::semantic::ErrorKind::Type)?;
		verify_true!(error.span.is_some())?;
	}
	Ok(())
}

fn template(text: &str) -> Result<super::Unresolved> {
	let syntax = syntax::parse_tokens(&tokens(text)?, ParseLimits::default())?;
	Ok(super::Unresolved::admit(syntax, CompileLimits::default())?)
}

fn exact(width: usize, angles: usize) -> Result<Routine<Unitary>> {
	let mut builder = QuantumRegionBuilder::new(width, 0)?;
	for i in 0..angles {
		let parameter = builder.parameter(format!("p{i}"))?;
		builder.global_phase(crate::Angle::parameter(parameter)?, &[])?;
	}
	Ok(Routine::<Unitary>::from_region(
		&builder.finish()?,
		CompileLimits::default(),
	)?)
}

#[gtest]
fn two_different_bindings_survive_a_wrong_width_or_angle_count_in_between() -> Result<()> {
	let template = template("routine turn(q0)[2] = capture_0; qubit a; qubit b; turn(0.5) a,b;")?;
	let captures = Captures::default();
	let original = exact(2, 1)?;
	let first = [Argument::coherent(0, Callee::Unitary(original.clone()))];
	let start = template.bind(&captures, &first)?;
	for (width, angles) in [(1, 1), (2, 0), (1, 2), (3, 0)] {
		let wrong = [Argument::coherent(
			0,
			Callee::Unitary(exact(width, angles)?),
		)];
		let error = template.bind(&captures, &wrong).err().or_fail()?;
		verify_eq!(error.span.or_fail()?.range().start, 22)?;
	}
	let second = [Argument::coherent(
		0,
		Callee::Numerical(exact(2, 1)?.adjoint().into()),
	)];
	let end = template.bind(&captures, &second)?;
	let (_, Callee::Unitary(first)) = start.imports().next().or_fail()? else {
		return fail!("the first import lost its unitary kind");
	};
	let (_, Callee::Numerical(second)) = end.imports().next().or_fail()? else {
		return fail!("the second import lost its numerical kind");
	};
	verify_true!(first.same_entry(&original))?;
	verify_false!(second.same_entry(&original))?;
	verify_true!(second.is_adjoint())?;
	Ok(())
}

#[gtest]
fn raw_inverse_and_signed_powers_require_unitary_handles_even_on_unused_paths() -> Result<()> {
	let exact = exact(1, 0)?;
	let strong = [Argument::unitary(0, exact.clone())];
	let weak = [Argument::coherent(0, Callee::Numerical(exact.into()))];
	let values = Captures::default();
	let definitions = "routine leaf[1] = capture_0; gate inner a { if(false) { leaf a; } } gate outer b { inner b; }";
	for (suffix, location) in [
		("gate unused q { inv @ inv @ outer q; }", "inv"),
		("if (false) { pow(0) @ inv @ outer q; }", "pow"),
		("pow(0) @ pow(-2) @ outer q;", "-2"),
		("input int count; pow(count) @ outer q;", "count)"),
	] {
		let text = format!("{definitions} qubit q; {suffix}");
		let program = template(&text)?;
		program.bind(&values, &strong)?.link(&[])?;
		let error = program.bind(&values, &weak).err().or_fail()?;
		verify_eq!(error.kind, crate::semantic::ErrorKind::Capability)?;
		verify_eq!(
			error.span.or_fail()?.range().start,
			text.find(location).or_fail()?
		)?;
	}
	let legal = template(&format!(
		"{definitions} input uint count; qubit q; pow(count) @ adjoint @ outer q;"
	))?;
	legal.bind(&values, &weak)?.link(&[])?;
	Ok(())
}

#[gtest]
fn scalar_slots_follow_the_rust_positions_even_when_a_branch_is_removed() -> Result<()> {
	use crate::classical::{FloatWidth, ScalarValue};
	let text = "if (false) { float a = capture_0; } routine leaf[1] = capture_1; qubit q; rx(capture_2) q;";
	let program = template(text)?;
	let handles = [Argument::coherent(1, Callee::Unitary(exact(1, 0)?))];
	let float = |v| ScalarValue::floating(FloatWidth::F64, v);
	let good = Captures {
		scalars: [float(-0.0)?, float(0.25)?].into(),
		..Captures::default()
	};
	program.bind(&good, &handles)?;
	for scalars in [
		vec![float(0.25)?],
		vec![float(1.)?, float(-0.)?, float(0.25)?],
		vec![float(1.)?, ScalarValue::bitstring("1")?],
	] {
		let wrong = Captures {
			scalars: scalars.into(),
			..Captures::default()
		};
		verify_true!(program.bind(&wrong, &handles).is_err())?;
	}
	let mut stale = good.clone();
	stale.exact = std::sync::Arc::new(std::collections::BTreeMap::from([(
		0,
		crate::Angle::radians(0.0)?,
	)]));
	verify_true!(program.bind(&stale, &handles).is_err())?;
	let bound = program.bind(&good, &handles)?;
	verify_eq!(
		bound
			.captures()
			.scalars
			.first()
			.or_fail()?
			.to_f64()?
			.to_bits(),
		(-0.0_f64).to_bits()
	)?;
	verify_eq!(
		bound
			.captures()
			.scalars
			.get(1)
			.or_fail()?
			.to_f64()?
			.to_bits(),
		0.25_f64.to_bits()
	)?;
	Ok(())
}

#[gtest]
fn every_unused_import_needs_its_original_position_and_signature() -> Result<()> {
	let program = template("routine one[1] = capture_0; routine pair[2] = capture_1;")?;
	let captures = Captures::default();
	let one = Callee::Unitary(exact(1, 0)?);
	let two = Callee::Unitary(exact(2, 0)?);
	for wrong in [
		vec![Argument::coherent(0, one.clone())],
		vec![
			Argument::coherent(0, one.clone()),
			Argument::coherent(0, two.clone()),
		],
		vec![
			Argument::coherent(0, one.clone()),
			Argument::coherent(1, two.clone()),
			Argument::coherent(2, one.clone()),
		],
		vec![
			Argument::coherent(0, two.clone()),
			Argument::coherent(1, one.clone()),
		],
	] {
		verify_true!(program.bind(&captures, &wrong).is_err())?;
	}
	program.bind(
		&captures,
		&[Argument::coherent(0, one), Argument::coherent(1, two)],
	)?;
	for text in [
		"routine one[1] = capture_0; routine pair[2] = capture_0;",
		"routine one[1] = capture_0; float t = capture_0;",
		"routine one[1] = capture_1; float t = capture_0;",
		"routine one[1] = capture_1;",
		"routine one(t,t)[1] = capture_0;",
		"if(false) { routine one[1] = capture_0; }",
		"routine one(t)[1] = capture_0; qubit q; one(t) q;",
	] {
		expect_true!(template(text).is_err(), "{text}");
	}
	Ok(())
}

#[gtest]
fn template_and_handle_share_the_budget_even_for_an_unused_declaration() -> Result<()> {
	let text = "routine step[1] = capture_0;";
	let syntax = syntax::parse_tokens(&tokens(text)?, ParseLimits::default())?;
	let limits = CompileLimits {
		storage_bytes: 64 * 1024,
		..CompileLimits::default()
	};
	let template = super::Unresolved::admit(syntax, limits)?;
	let values = Captures::default();
	let small = exact(1, 0)?.repeat(1_000_000)?;
	template.bind(&values, &[Argument::coherent(0, Callee::Unitary(small))])?;
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	for _ in 0..512 {
		builder.gate(crate::quantum::Gate::H, &[builder.qubit(0)?], &[])?;
	}
	let large = Routine::<Unitary>::from_region(&builder.finish()?, CompileLimits::default())?;
	let handles = [Argument::coherent(0, Callee::Unitary(large))];
	let error = template.bind(&values, &handles).err().or_fail()?;
	verify_eq!(error.kind, crate::semantic::ErrorKind::Resource)
}

#[gtest]
fn a_forged_coherent_obligation_cannot_replace_an_exact_one() -> Result<()> {
	let source = "routine step[1] = capture_0; qubit q; inv @ step q;";
	let template = template(source)?;
	let captures = Captures::default();
	let handle = exact(1, 0)?;
	verify_eq!(
		template.requirements().next(),
		Some((0, Requirement::Unitary))
	)?;
	let forged = [Argument::coherent(0, Callee::Unitary(handle.clone()))];
	verify_true!(template.bind(&captures, &forged).is_err())?;
	let real = [Argument::unitary(0, handle)];
	template.bind(&captures, &real)?;
	verify_true!(
		crate::semantic::admit(template.syntax().clone(), CompileLimits::default()).is_err()
	)
}

#[gtest]
fn an_ordinary_identifier_called_routine_keeps_its_meaning() -> Result<()> {
	for text in [
		"int routine = 0; routine += 1;",
		"gate routine wire { x wire; } qubit[2] q; routine q[1];",
		"gate move(routine) wire { ry(routine) wire; } qubit q; move(0.25) q;",
	] {
		let syntax = syntax::parse_tokens(&tokens(text)?, ParseLimits::default())?;
		crate::semantic::admit(syntax, CompileLimits::default())?;
	}
	Ok(())
}

fn scalar(value: f64) -> Result<Captures> {
	use crate::classical::{FloatWidth, ScalarValue};
	Ok(Captures {
		scalars: [ScalarValue::floating(FloatWidth::F64, value)?].into(),
		exact: std::collections::BTreeMap::from([(0, crate::Angle::radians(value)?)]).into(),
		..Captures::default()
	})
}

#[gtest]
fn relinking_after_a_depth_failure_keeps_both_invocations_independent() -> Result<()> {
	let limits = CompileLimits {
		call_depth: 3,
		..CompileLimits::default()
	};
	let input = tokens(
		"routine pulse(t)[1] = capture_0; gate wrap q { pulse(capture_1) q; } qubit q; wrap q;",
	)?;
	let syntax = syntax::parse_tokens(&input, ParseLimits::default())?;
	let source = super::Unresolved::admit(syntax, limits)?;
	let bind = |value, handle| -> Result<crate::routine::link::Linked> {
		let values = scalar(value)?;
		let handles = [Argument::coherent(0, Callee::Unitary(handle))];
		Ok(source.bind(&values, &handles)?.link(&[])?)
	};
	let pulse = exact(1, 1)?;
	let first = bind(-0.0, pulse.clone())?;
	let nested = pulse.conjugated_by(&pulse, limits)?;
	let handles = [Argument::coherent(0, Callee::Unitary(nested))];
	let values = scalar(0.25)?;
	let failed = source.bind(&values, &handles)?.link(&[]).err().or_fail()?;
	verify_eq!(
		failed.resource.or_fail()?.resource,
		crate::diagnostic::ResourceKind::CallFrames
	)?;
	let second = bind(0.5, exact(1, 1)?)?;
	verify_ne!(first.verified().snapshot(), second.verified().snapshot())?;
	for (linked, expected) in [(first, -0.0_f64), (second, 0.5)] {
		let checked = linked.verified();
		let mut bindings = crate::vm::caller::Bindings::new::<std::io::Error>(
			checked,
			crate::vm::InterpreterLimits::default(),
		)?;
		let call = invocation(checked, &[])?;
		let admitted = bindings.admit::<std::io::Error>(call, progress())?;
		let (_, mut replay) = admitted.into_replay();
		replay.enter(0, 0).or_fail()?;
		verify_eq!(replay.phase(0).or_fail()?.to_bits(), expected.to_bits())?;
	}
	Ok(())
}

fn invocation<'a>(
	checked: &crate::ssa::VerifiedRoutineProgram,
	angles: &'a [f64],
) -> Result<crate::vm::caller::Invocation<'a>> {
	use crate::{
		ssa::InstructionKind,
		vm::{RuntimeCause, repetition::BoundPower},
	};
	let program = checked.program();
	let (routine, modifiers) = program
		.blocks
		.iter()
		.filter(|block| block.region == program.entry)
		.flat_map(|block| &block.instructions)
		.find_map(|item| match &item.kind {
			InstructionKind::Call {
				region, modifiers, ..
			} => Some((*region, modifiers)),
			_ => None,
		})
		.or_fail()?;
	Ok(crate::vm::caller::Invocation {
		routine,
		width: std::num::NonZeroUsize::MIN,
		power: BoundPower::bind::<std::io::Error>(modifiers, |_| Err(RuntimeCause::Uninitialized))
			.or_fail()?,
		angles,
	})
}

fn progress() -> crate::vm::caller::Progress<'static> {
	crate::vm::caller::Progress {
		context: &[],
		steps: 0,
		instruction: 0,
		span: None,
		completed_measurements: 0,
		completed_resets: 0,
	}
}

#[gtest]
fn numerical_capability_reaches_the_outer_call_even_for_a_zero_power_collision() -> Result<()> {
	use crate::vm::{RuntimeCause, caller::Bindings};
	let text = "gate wrap(t) q { inner(t) q; }
		routine pair[2] = capture_0;
		gate inner(t) q { pow(0) @ pair q[int(t)],q[int(t)+0]; }
		qubit q; adjoint @ wrap(0.0) q;";
	let source = template(text)?;
	let handles = [Argument::coherent(
		0,
		Callee::Numerical(exact(2, 0)?.into()),
	)];
	let linked = source.bind(&Captures::default(), &handles)?.link(&[])?;
	let checked = linked.verified();
	let call = invocation(checked, &[0.0])?;
	verify_true!(Routine::<Unitary>::from_verified(checked, call.routine).is_err())?;
	let mut bindings =
		Bindings::new::<std::io::Error>(checked, crate::vm::InterpreterLimits::default())?;
	let error = bindings
		.admit::<std::io::Error>(call, progress())
		.err()
		.or_fail()?;
	verify_true!(matches!(error.cause, RuntimeCause::Alias))?;
	verify_eq!(
		error.span.or_fail()?.range().start,
		text.find("pow").or_fail()?
	)
}

#[gtest]
fn an_imported_failure_is_checked_in_source_order_under_zero_and_adjoint() -> Result<()> {
	use crate::{
		classical::ValueError,
		vm::{RuntimeCause, caller::Bindings},
	};
	let leaf = "gate leaf(t) q { ry(1.0/t) q; } qubit a; leaf(2.0) a;";
	let library = template(leaf)?.bind(&Captures::default(), &[])?.link(&[])?;
	let child = invocation(library.verified(), &[2.0])?.routine;
	let handle = library.routine::<Unitary>(child)?;
	let source = template(
		"routine pulse(t)[1] = capture_0;
		 gate wrap q { pulse(0.5) q; pulse(0.0) q; }
		 qubit q; pow(0) @ inv @ wrap q;",
	)?;
	let handles = [Argument::unitary(0, handle)];
	let reserved = [SourceId::new(0), SourceId::new(1)];
	let linked = source
		.bind(&Captures::default(), &handles)?
		.link(&reserved)?;
	let checked = linked.verified();
	let call = invocation(checked, &[])?;
	let mut bindings =
		Bindings::new::<std::io::Error>(checked, crate::vm::InterpreterLimits::default())?;
	let error = bindings
		.admit::<std::io::Error>(call, progress())
		.err()
		.or_fail()?;
	verify_true!(matches!(
		error.cause,
		RuntimeCause::Value(ValueError::DivisionByZero)
	))?;
	let span = error.span.or_fail()?;
	verify_false!(reserved.contains(&span.source()))?;
	verify_eq!(span.range().start, leaf.find("1.0/t").or_fail()?)?;
	verify_eq!(
		linked.source_origin(span.source()),
		Some((Some(library.verified().snapshot()), SourceId::new(13)))
	)
}

#[gtest]
fn structured_calls_preserve_shared_imports_and_independent_capture_namespaces() -> Result<()> {
	use crate::{KrausChannel, MatrixPolicy, Numerical, NumericalOperator, QuantumPayload};
	use num_complex::Complex64;
	let limits = CompileLimits::default();
	let input = tokens(
		"routine pulse[1] = capture_0;
		 gate wrap a { rz(0.0) a; pulse a; rx(0.0) a; }
		 routine again[1] = capture_1;
		 qubit q; wrap q; again q;",
	)?;
	let mut syntax = syntax::parse_tokens(&input, ParseLimits::default())?;
	// Structured builders may reuse one scalar argument, independently
	// of both the declaration indices and the payload keys.
	for item in &mut syntax.statements {
		if let syntax::StatementKind::GateDeclaration { body, .. } = &mut item.kind {
			for statement in body {
				if let syntax::StatementKind::Gate { arguments, .. } = &mut statement.kind {
					for argument in arguments {
						argument.kind = syntax::ExpressionKind::Capture(0);
					}
				}
			}
		}
	}
	syntax.statements.push(syntax::Statement {
		kind: syntax::StatementKind::Payload {
			capture: 0,
			operands: vec![syntax::Expression {
				kind: syntax::ExpressionKind::Name("q".into()),
				span: None,
			}],
		},
		span: None,
	});
	let policy = MatrixPolicy::default();
	let matrix = NumericalOperator::from_fn(2, policy, |i, j| Complex64::from(f64::from(i != j)))?;
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	builder.numerical(matrix.clone(), &[builder.qubit(0)?], &[])?;
	let child = Callee::Numerical(Routine::<Numerical>::from_region(
		&builder.finish()?,
		0.0,
		policy,
		limits,
	)?);
	let handles = [child.clone(), child].map(super::Declaration::Gate);
	let channel = KrausChannel::new(vec![matrix.clone()], 1.0e-7, policy)?;
	let values = Captures {
		quantum: std::collections::BTreeMap::from([(0, QuantumPayload::Channel(channel))]).into(),
		..scalar(-0.0)?
	};
	let linked = super::structured(&syntax, &values, &handles, &[], limits)?;
	let checked = linked.verified();
	verify_eq!(checked.reachable_matrices().count(), 1)?;
	let (_, retained, _) = checked.reachable_matrices().next().or_fail()?;
	verify_eq!(retained.storage(), matrix.storage())?;
	let (_, channel) = checked.reachable_channels().next().or_fail()?;
	verify_eq!(channel.tolerance().to_bits(), 1.0e-7_f64.to_bits())?;
	verify_eq!(
		channel.operators().first().or_fail()?.storage(),
		matrix.storage()
	)?;
	let mut bindings = crate::vm::caller::Bindings::new::<std::io::Error>(
		checked,
		crate::vm::InterpreterLimits::default(),
	)?;
	let admitted = bindings.admit::<std::io::Error>(invocation(checked, &[])?, progress())?;
	let (_, replay) = admitted.into_replay();
	for gate in [0, 2] {
		verify_eq!(
			replay.gate_argument(gate, 0).or_fail()?.to_bits(),
			(-0.0_f64).to_bits()
		)?;
	}
	Ok(())
}

#[gtest]
fn declarations_share_one_child_but_keep_independently_bound_owners_apart() -> Result<()> {
	let library = template(
		"routine seed[1] = capture_0; gate step q { seed q; gphase(capture_1); } qubit a; step a;",
	)?;
	let handles = [Argument::coherent(0, Callee::Unitary(exact(1, 0)?))];
	let bind = |value| -> Result<Callee> {
		let linked = library.bind(&scalar(value)?, &handles)?.link(&[])?;
		let step = invocation(linked.verified(), &[])?.routine;
		Ok(Callee::Unitary(linked.routine::<Unitary>(step)?))
	};
	let left = bind(0.5)?;
	let right = bind(1.25)?;
	let source = template(
		"routine first[1] = capture_0; routine unused[1] = capture_1;
		 gate both a { first a; second a; }
		 routine second[1] = capture_2; qubit q; both q;",
	)?;
	let handles = [
		Argument::coherent(0, left.clone()),
		Argument::coherent(1, left),
		Argument::coherent(2, right),
	];
	let linked = source.bind(&Captures::default(), &handles)?.link(&[])?;
	let &[first, unused, second] = linked.declarations() else {
		return fail!("missing declaration");
	};
	verify_true!(
		linked
			.routine::<Unitary>(first)?
			.same_entry(&linked.routine::<Unitary>(unused)?)
	)?;
	verify_false!(
		linked
			.routine::<Unitary>(first)?
			.same_entry(&linked.routine::<Unitary>(second)?)
	)?;
	let checked = linked.verified();
	let mut bindings = crate::vm::caller::Bindings::new::<std::io::Error>(
		checked,
		crate::vm::InterpreterLimits::default(),
	)?;
	let admitted = bindings.admit::<std::io::Error>(invocation(checked, &[])?, progress())?;
	let (_, mut replay) = admitted.into_replay();
	for (site, expected) in [(0, 0.5_f64), (1, 1.25)] {
		replay.enter(site, 0).or_fail()?;
		verify_eq!(replay.phase(0).or_fail()?.to_bits(), expected.to_bits())?;
		replay.leave().or_fail()?;
	}
	Ok(())
}

#[gtest]
fn structured_counts_use_the_wrapped_handle_capability_before_simplification() -> Result<()> {
	let limits = CompileLimits::default();
	let exact = exact(1, 0)?;
	let strong = [super::Declaration::Gate(Callee::Unitary(exact.clone()))];
	let weak = [super::Declaration::Gate(Callee::Numerical(exact.into()))];
	let values = Captures::default();
	for (source, legal) in [
		(
			"routine child[1] = capture_0; gate wrap a { child a; } qubit q; input uint n; pow(n) @ adjoint @ wrap q;",
			true,
		),
		(
			"routine child[1] = capture_0; gate wrap a { child a; } qubit q; const int n = 2; pow(n) @ wrap q;",
			true,
		),
		(
			"routine child[1] = capture_0; gate wrap a { child a; } qubit q; input int n; pow(0) @ pow(n) @ wrap q;",
			false,
		),
		(
			"routine child[1] = capture_0; gate wrap a { child a; } qubit q; if (false) { inv @ inv @ wrap q; }",
			false,
		),
	] {
		let syntax = syntax::parse_tokens(&tokens(source)?, ParseLimits::default())?;
		super::structured(&syntax, &values, &strong, &[], limits)?;
		let result = super::structured(&syntax, &values, &weak, &[], limits);
		if legal {
			result?;
		} else {
			let error = result.err().or_fail()?;
			verify_eq!(error.kind, crate::semantic::ErrorKind::Capability)?;
			verify_true!(error.span.or_fail()?.range().start > source.find("qubit q").or_fail()?)?;
		}
	}
	Ok(())
}

#[gtest]
fn forwarding_an_interleaved_signature_orders_even_an_unused_angle() -> Result<()> {
	use crate::quantum::ControlState::{One, Zero};
	let limits = CompileLimits::default();
	let syntax = syntax::parse_tokens(
		&tokens("gate move(t,u) q { x q; }")?,
		ParseLimits::default(),
	)?;
	let library = crate::semantic::linked(&syntax, limits)?;
	let mut candidate = library.program().clone();
	let row = candidate
		.routines
		.iter_mut()
		.find(|r| r.name == "move")
		.or_fail()?;
	row.parameters.swap(1, 2);
	let id = row.id;
	let owner = candidate.verify(limits)?;
	let plain = Routine::<Unitary>::from_verified(&owner, id)?;
	let view = plain
		.controlled(&[Zero, One], limits)?
		.adjoint()
		.repeat(3)?;
	let source = template(
		"routine pulse(t,u)[3] = capture_0; qubit a; qubit b; qubit c; qubit d;
		 negctrl @ pow(2) @ pulse(0.5,0.25) d,a,b,c;",
	)?;
	let handles = [Argument::coherent(0, Callee::Unitary(view))];
	let linked = source.bind(&Captures::default(), &handles)?.link(&[])?;
	let checked = linked.verified();
	let call = invocation(checked, &[0.5, 0.25])?;
	let mut bindings = crate::vm::caller::Bindings::new::<std::io::Error>(
		checked,
		crate::vm::InterpreterLimits::default(),
	)?;
	let admitted = bindings.admit::<std::io::Error>(call, progress())?;
	verify_eq!(admitted.into_replay().0.steps(), 6)
}
