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
		program.bind(&values, &strong)?;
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
	legal.bind(&values, &weak)?;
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
