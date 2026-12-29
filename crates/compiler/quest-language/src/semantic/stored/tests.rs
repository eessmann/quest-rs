use super::{encode, load};
use crate::{
	Routine, SourceId, SourceMap, SourceSnapshot, Unitary,
	quantum::QuantumRegionBuilder,
	semantic::{
		CompileLimits,
		template::{Argument, Files, Unresolved},
	},
	ssa::Captures,
	syntax::{self, ParseLimits, TokenKind},
};
use googletest::prelude::*;

pub fn template(text: &str) -> Result<(Unresolved, std::sync::Arc<Files>)> {
	let snapshot = SourceSnapshot::new(SourceId::new(u64::MAX), "template", text);
	let mut tokens = syntax::lex(&snapshot, ParseLimits::default())?;
	for token in &mut tokens {
		if let TokenKind::Identifier(name) = &token.kind
			&& let Some(index) = name.strip_prefix("capture_")
		{
			token.kind = TokenKind::Capture(index.parse()?);
		}
	}
	let mut map = SourceMap::default();
	map.insert(snapshot)?;
	let (files, limits) = Files::new(map, vec![], CompileLimits::default())?;
	let module = syntax::parse_tokens(&tokens, ParseLimits::default())?;
	Ok((Unresolved::admit(module, limits)?, files))
}

fn gate(width: usize) -> Result<Routine<Unitary>> {
	let region = QuantumRegionBuilder::new(width, 0)?.finish()?;
	Ok(Routine::<Unitary>::from_region(
		&region,
		CompileLimits::default(),
	)?)
}

#[gtest]
fn unused_import_keeps_its_rust_location_and_requires_the_declared_interface() -> Result<()> {
	let (input, sources) = template("routine unused[2] = capture_0;")?;
	let limits = CompileLimits::default();
	let bytes = encode(&input, &sources, limits)?;
	let (restored, files) = load(&bytes, limits)?;
	let invoke = |handle| {
		restored.invoke(
			&Captures::default(),
			&[Argument::routine(0, handle)],
			&files,
		)
	};
	let mut angled = QuantumRegionBuilder::new(2, 0)?;
	let theta = crate::Angle::parameter(angled.parameter("theta")?)?;
	angled.global_phase(theta, &[])?;
	for bad in [
		gate(1)?,
		Routine::<Unitary>::from_region(&angled.finish()?, limits)?,
	] {
		let wrong = invoke(bad).err().or_fail()?;
		verify_eq!(files.sources().slice(wrong.span.or_fail()?)?, "capture_0")?;
		verify_true!(wrong.message.contains("expected width 2 and angle count 0"))?;
	}
	verify_eq!(invoke(gate(2)?)?.declarations().len(), 1)
}

#[gtest]
fn switch_default_before_case_binds_rust_positions_before_control_flow_order() -> Result<()> {
	use crate::{
		classical::{FloatWidth, ScalarValue, Width},
		vm::{ClassicalValue, InterpreterLimits, RunInputs, direct},
	};
	let (source, files) = template(
		"input int pick; output float answer = 0.0;
         switch (pick) {
             default { answer = capture_0; }
             case 0, 2 { answer = capture_1; }
         }",
	)?;
	let limits = CompileLimits::default();
	let bytes = encode(&source, &files, limits)?;
	let (restored, files) = load(&bytes, limits)?;
	let float = |v| ScalarValue::floating(FloatWidth::F64, v);
	let captures = Captures {
		scalars: [float(-0.25)?, float(0.75)?].into(),
		..Captures::default()
	};
	let linked = restored.invoke(&captures, &[], &files)?;
	let runnable = linked.verified().runnable().or_fail()?;
	for (pick, expected) in [(0, 0.75), (1, -0.25), (2, 0.75)] {
		let mut inputs = RunInputs::default();
		inputs.insert(
			"pick",
			ClassicalValue::Scalar(ScalarValue::signed(Width::new(64)?, pick)?),
		)?;
		let out = direct::run(
			runnable,
			&mut NoEffects,
			&inputs,
			InterpreterLimits::default(),
		)?;
		verify_eq!(
			out.outputs.get("answer"),
			Some(&ClassicalValue::Scalar(float(expected)?))
		)?;
	}
	Ok(())
}

pub(in crate::semantic) struct NoEffects;

impl crate::vm::QuantumBackend for NoEffects {
	type Error = std::io::Error;
	fn apply_gate(&mut self, _: crate::vm::GateRequest<'_>) -> std::io::Result<()> {
		Err(std::io::Error::other("unexpected gate"))
	}
	fn reset(&mut self, _: usize) -> std::io::Result<()> {
		Err(std::io::Error::other("unexpected reset"))
	}
	fn measure(&mut self, _: usize) -> std::io::Result<bool> {
		Err(std::io::Error::other("unexpected measurement"))
	}
	fn barrier(&mut self, _: &[usize]) -> std::io::Result<()> {
		Err(std::io::Error::other("unexpected barrier"))
	}
}

mod structured;

#[gtest]
fn loop_ranges_sets_and_arrays_preserve_the_selected_terms() -> Result<()> {
	use crate::{
		classical::{ScalarValue, Width},
		vm::{ClassicalValue, InterpreterLimits, RunInputs, direct},
	};
	let (program, files) = template(
		"array[int,2] terms = {1,3}; output int total = 0;
         for int i in terms { total += i; }
         for int j in [1:2:5] { if (j == 3) { continue; } total += j; }
         for int k in {2,4,8} { if (k > 4) { break; } total += k; }
         while (total < 19) { total += 2; }",
	)?;
	let limits = CompileLimits::default();
	let bytes = encode(&program, &files, limits)?;
	let (restored, files) = load(&bytes, limits)?;
	let checked = restored.invoke(&Captures::default(), &[], &files)?;
	let output = direct::run(
		checked.verified().runnable().or_fail()?,
		&mut NoEffects,
		&RunInputs::default(),
		InterpreterLimits::default(),
	)?;
	// (1+3) + (1+5) + (2+4) + two increments of 2.
	verify_eq!(
		output.outputs.get("total"),
		Some(&ClassicalValue::Scalar(ScalarValue::signed(
			Width::new(64)?,
			20
		)?))
	)
}

#[gtest]
fn deep_template_preserves_the_last_legal_level_and_refuses_excess_depth() -> Result<()> {
	use crate::syntax::{Expression, ExpressionKind as E, Statement, StatementKind as S};
	let limits = CompileLimits::default();
	let mut statements = Vec::new();
	let mut value = Expression {
		kind: E::Bool(true),
		span: None,
	};
	let mut call = value.clone();
	let mut array = value.clone();
	let mut ty = syntax::Type::Scalar(syntax::ScalarKind::Bool, None);
	for _ in 0..255 {
		call = Expression {
			span: None,
			kind: E::Call("f".to_owned(), vec![call]),
		};
		array = Expression {
			span: None,
			kind: E::Array(vec![array]),
		};
		ty = syntax::Type::Array {
			element: Box::new(ty),
			dimensions: vec![],
			reference: false,
		};
		statements = vec![Statement {
			span: None,
			kind: S::If {
				condition: Expression {
					kind: E::Bool(false),
					span: None,
				},
				then_body: statements,
				else_body: vec![],
			},
		}];
		value = Expression {
			span: None,
			kind: E::Unary(syntax::UnaryOperator::Not, Box::new(value)),
		};
	}
	let statement = Statement {
		span: None,
		kind: S::Declare {
			name: "result".into(),
			ty: syntax::Type::Scalar(syntax::ScalarKind::Bool, None),
			initializer: Some(value),
			qualifier: syntax::Qualifier::Output,
		},
	};
	let (files, _) = Files::new(SourceMap::default(), vec![], limits)?;
	let expression = |e| Statement {
		span: None,
		kind: S::Expression(e),
	};
	let nested = Statement {
		span: None,
		kind: S::Declare {
			name: "typed".into(),
			ty,
			initializer: None,
			qualifier: syntax::Qualifier::Local,
		},
	};
	for body in [
		statements,
		vec![statement],
		vec![expression(call)],
		vec![expression(array)],
		vec![nested],
	] {
		let module = syntax::Module { statements: body };
		drop(module.clone());
		let mut w = crate::ssa::storage::Writer::buffer(limits, 0)?;
		super::write_syntax(&mut w, &module)?;
		let bytes = w.finish();
		let short = CompileLimits {
			call_depth: 63,
			..limits
		};
		let mut r = crate::ssa::storage::Reader::new(&bytes, short)?;
		verify_eq!(
			super::read_syntax(&mut r, &files, super::Form::Template)
				.err()
				.or_fail()?
				.kind,
			crate::semantic::ErrorKind::Resource
		)?;
		let mut r = crate::ssa::storage::Reader::new(&bytes, limits)?;
		let (loaded, _) = super::read_syntax(&mut r, &files, super::Form::Template)?;
		r.finish()?;
		drop(loaded.clone());
		drop(loaded);
	}
	Ok(())
}
#[gtest]
fn transitive_raw_modifiers_still_restrict_an_unused_declaration() -> Result<()> {
	use crate::{
		Numerical,
		semantic::{ErrorKind, template::Requirement},
	};
	let strong = gate(1)?;
	let weak: Routine<Numerical> = strong.clone().into();
	let limits = CompileLimits::default();
	for (suffix, required) in [
		("gate unused q { inv @ inv @ outer q; }", Some("inv")),
		("if (false) { pow(0) @ inv @ outer q; }", Some("pow")),
		("pow(0) @ pow(-2) @ outer q;", Some("-2")),
		("input int n; pow(n) @ outer q;", Some("n)")),
		("input uint n; pow(n) @ adjoint @ outer q;", None),
	] {
		let text = format!(
			"routine leaf[1] = capture_0; gate inner a {{ if(false) {{ leaf a; }} }} gate outer b {{ inner b; }} qubit q; {suffix}"
		);
		let (input, files) = template(&text)?;
		let (restored, files) = load(&encode(&input, &files, limits)?, limits)?;
		let bind = |arg| restored.invoke(&Captures::default(), &[arg], &files);
		let weak = bind(Argument::routine(0, weak.clone()));
		if let Some(token) = required {
			verify_eq!(
				restored.requirements().next(),
				Some((0, Requirement::Unitary))
			)?;
			let error = weak.err().or_fail()?;
			verify_eq!(error.kind, ErrorKind::Capability)?;
			verify_eq!(
				error.span.or_fail()?.range().start,
				text.find(token).or_fail()?
			)?;
			verify_true!(bind(Argument::routine(0, strong.clone())).is_err())?;
			bind(Argument::unitary(0, strong.clone()))?;
		} else {
			weak?;
		}
	}
	Ok(())
}

#[gtest]
fn a_late_missing_scalar_recovers_its_rust_coordinates_without_a_text_snapshot() -> Result<()> {
	use crate::{Stage, semantic::template::MacroLocation};
	let (input, _) = template("qubit q; rz(capture_0) q;")?;
	let span = input.scalar_site(0).or_fail()?.1.or_fail()?;
	let locations = vec![MacroLocation {
		span,
		file: "caller.rs".into(),
		line: 61,
		column: 9,
	}];
	let limits = CompileLimits::default();
	let (files, _) = Files::new(SourceMap::default(), locations, limits)?;
	let bytes = encode(&input, &files, limits)?;
	let (loaded, files) = load(&bytes, limits)?;
	let error = loaded
		.invoke(&Captures::default(), &[], &files)
		.err()
		.or_fail()?;
	let diagnostic = MacroLocation::attach(
		error.into_diagnostic(Stage::Admission, files.sources().clone()),
		files.locations(),
	);
	verify_eq!(diagnostic.notes, ["Rust source location: caller.rs:61:9"])
}

#[gtest]
fn barrier_in_source_gate_keeps_its_original_failure_and_step_count() -> Result<()> {
	use crate::vm::{InterpreterLimits, RunInputs, RuntimeCause, direct};
	let (input, files) = template("gate fenced a { barrier a; } qubit q; fenced q;")?;
	let limits = CompileLimits::default();
	let (restored, files) = load(&encode(&input, &files, limits)?, limits)?;
	let program = restored.invoke(&Captures::default(), &[], &files)?;
	for steps in [7, 8] {
		let result = direct::run(
			program.verified().runnable().or_fail()?,
			&mut NoEffects,
			&RunInputs::default(),
			InterpreterLimits {
				steps,
				..InterpreterLimits::default()
			},
		);
		verify_true!(matches!(
			(steps, result.err().or_fail()?.cause),
			(7, RuntimeCause::StepLimit)
				| (
					8,
					RuntimeCause::InvalidVerifiedProgram("barrier inside unitary gate")
				)
		))?;
	}
	Ok(())
}
mod limits;
pub(in crate::semantic) use limits::minimum;
mod nesting;

#[gtest]
fn a_stored_standard_gate_cannot_override_the_pinned_registry() -> Result<()> {
	use crate::{qasm, semantic::ErrorKind, ssa::storage::Writer};
	let root = SourceSnapshot::new(
		SourceId::new(0),
		"caller",
		"include \"stdgates.inc\"; qubit q; x q;",
	);
	let parsed = qasm::parse(
		root,
		&mut qasm::StandardLibrary::new(SourceId::new(1)),
		qasm::ImportLimits::default(),
	)?;
	let limits = CompileLimits::default();
	let (files, remaining) = Files::new(parsed.sources().clone(), vec![], limits)?;
	let input = qasm::admit_template(parsed.expanded().clone(), parsed.sources(), remaining)?;
	let (loaded, files) = load(&encode(&input, &files, limits)?, limits)?;
	loaded.invoke(&Captures::default(), &[], &files)?;
	// Reinsert an intrinsic declaration bearing the real library span. The
	// language accepts no such override, even if the declaration is unused.
	let mut forged = parsed.expanded().clone();
	forged
		.statements
		.retain(|s| matches!(&s.kind,syntax::StatementKind::GateDeclaration{name,..} if name=="x"));
	let mut writer = Writer::buffer(limits, 0)?;
	super::FileOrdinals::default().write(&mut writer, &files)?;
	super::write_syntax(&mut writer, &forged)?;
	verify_eq!(
		load(&writer.finish(), limits).err().or_fail()?.kind,
		ErrorKind::DuplicateSymbol
	)
}

#[gtest]
fn agreement_preserves_aliases_even_when_the_verified_tables_match() -> Result<()> {
	use crate::routine::inspect::{Checked, Digest};
	let (source, files) = template(
		"routine first[1] = capture_0; routine second[1] = capture_1; routine unused[1] = capture_2;",
	)?;
	let build = |same: bool, width| -> Result<_> {
		let first = gate(1)?;
		let second = gate(width)?;
		let alias = if same { first.clone() } else { second.clone() };
		let input = source.invoke(
			&Captures::default(),
			&[
				Argument::routine(0, first),
				Argument::routine(1, second),
				Argument::routine(2, alias),
			],
			&files,
		)?;
		let mut table = Digest::default();
		table.checked(
			[Checked::program(input.verified())],
			CompileLimits::default(),
		)?;
		let mut original = Digest::default();
		original.checked(
			[
				Checked::original(&input),
				Checked::program(input.verified()),
			],
			CompileLimits::default(),
		)?;
		Ok((table.finalize(), original.finalize()))
	};
	let left = build(true, 1)?;
	verify_true!(build(true, 2).is_err())?;
	verify_eq!(left, build(true, 1)?)?;
	let right = build(false, 1)?;
	verify_eq!(left.0, right.0)?;
	verify_ne!(left.1, right.1)
}

#[gtest]
fn agreement_distinguishes_selection_of_identical_bodies_in_one_table() -> Result<()> {
	use crate::routine::inspect::{Checked, Digest};
	let (source, files) = template("gate first q { } gate second q { }")?;
	let input = source.invoke(&Captures::default(), &[], &files)?;
	let compare = |index| -> Result<_> {
		let handle = input.routine::<Unitary>(input.verified().program().routine_id(index))?;
		let mut digest = Digest::default();
		digest.checked([Checked::routine(&handle)], CompileLimits::default())?;
		Ok(digest.finalize())
	};
	verify_ne!(compare(1)?, compare(2)?)
}
