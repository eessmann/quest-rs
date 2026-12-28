//! Original and restored syntax at the admission limits, without a parser.
use super::{CompileLimits, Unresolved};
use crate::{
	diagnostic::ResourceKind,
	syntax::{Expression, ExpressionKind as E, Module, Statement, StatementKind as S},
};
use googletest::prelude::*;

fn expression(kind: E) -> Expression {
	Expression { kind, span: None }
}

fn statement(kind: S) -> Statement {
	Statement { kind, span: None }
}

fn nested(depth: usize, test: bool, in_else: bool) -> Module {
	let mut statements = Vec::new();
	for _ in 0..depth {
		let (then_body, else_body) = if in_else {
			(vec![], statements)
		} else {
			(statements, vec![])
		};
		statements = vec![statement(S::If {
			condition: expression(E::Bool(test)),
			then_body,
			else_body,
		})];
	}
	Module { statements }
}

#[gtest]
fn retained_syntax_refuses_deep_input_before_compiling_either_arm() -> Result<()> {
	let limits = CompileLimits {
		storage_bytes: 1,
		..CompileLimits::default()
	};
	for in_else in [false, true] {
		let module = nested(255, false, in_else);
		drop(module.clone());
		let error = Unresolved::admit(module, limits).err().or_fail()?;
		let usage = error.resource.or_fail()?;
		verify_eq!(usage.resource, ResourceKind::StorageBytes)?;
		verify_gt!(usage.requested, usage.limit)?;
	}
	Ok(())
}

#[gtest]
fn rejecting_a_wide_source_needs_only_the_diagnostic_allocation() -> Result<()> {
	let mut statements = Vec::with_capacity(8192);
	statements.resize_with(4097, || statement(S::Break));
	let module = Module { statements };
	let limits = CompileLimits {
		storage_bytes: 1,
		..CompileLimits::default()
	};
	let mut result = None;
	let allocations = allocation_counter::measure(|| {
		result = Some(Unresolved::admit(module, limits));
	});
	let error = result.or_fail()?.err().or_fail()?;
	let usage = error.resource.or_fail()?;
	verify_eq!(usage.resource, ResourceKind::StorageBytes)?;
	// The rejected syntax is owned before measurement. No traversal table
	// proportional to the list length fits, even on the failure path.
	verify_le!(
		allocations.bytes_total,
		u64::try_from(error.message.capacity())?
	)?;
	Ok(())
}

fn restore_pair(
	linked: &crate::semantic::template::Invocation,
) -> Result<crate::ssa::VerifiedRoutineProgram> {
	use crate::semantic::template::storage;
	let limits = CompileLimits::default();
	let (bytes, _) = storage::encode(linked, linked.verified(), limits)?;
	let (_, current, _) =
		storage::load(&bytes, limits, crate::MatrixPolicy::default(), 0)?.into_parts();
	Ok(current)
}

fn run(
	source: &Unresolved,
	files: &std::sync::Arc<crate::semantic::template::Files>,
	steps: usize,
) -> Result<crate::vm::RunOutput> {
	use crate::{
		ssa::Captures,
		vm::{InterpreterLimits, RunInputs, RuntimeCause, direct},
	};
	let linked = source.invoke(&Captures::default(), &[], files)?;
	let restored = restore_pair(&linked)?;
	let entry = linked.verified().runnable().or_fail()?;
	let limits = InterpreterLimits {
		steps,
		..InterpreterLimits::default()
	};
	let dispatch = direct::prepared::prepare_dispatch(entry, limits)?;
	let inputs = RunInputs::default();
	let output = direct::run(entry, &mut super::NoEffects, &inputs, limits)?;
	verify_eq!(output.steps, steps)?;
	let current = restored.runnable().or_fail()?;
	verify_eq!(
		direct::run_prepared(
			current,
			&direct::prepared::prepare_dispatch(current, limits)?,
			&mut super::NoEffects,
			&inputs,
			limits
		)?,
		output
	)?;
	verify_eq!(
		direct::run_prepared(entry, &dispatch, &mut super::NoEffects, &inputs, limits)?,
		output
	)?;
	let short = InterpreterLimits {
		steps: steps.checked_sub(1).or_fail()?,
		..limits
	};
	for result in [
		direct::run(entry, &mut super::NoEffects, &inputs, short),
		direct::run_prepared(entry, &dispatch, &mut super::NoEffects, &inputs, short),
	] {
		verify_true!(matches!(
			result.err().or_fail()?.cause,
			RuntimeCause::StepLimit
		))?;
	}
	Ok(output)
}

fn round_trip(module: Module, steps: usize) -> Result<crate::vm::RunOutput> {
	use crate::{SourceMap, semantic::template::Files};
	let limits = CompileLimits::default();
	let (files, remaining) = Files::new(SourceMap::default(), vec![], limits)?;
	let source = Unresolved::admit(module, remaining)?;
	let first = run(&source, &files, steps)?;
	let bytes = super::encode(&source, &files, limits)?;
	drop(source);
	let (restored, files) = super::load(&bytes, limits)?;
	drop(restored.syntax().clone());
	verify_eq!(run(&restored, &files, steps)?, first)?;
	Ok(first)
}

#[gtest]
fn last_legal_branch_runs_with_original_steps_and_block_limit() -> Result<()> {
	// Entry costs one step. Each visited block costs two and each test one.
	for (condition, in_else, steps) in [(false, false, 8), (true, false, 1278), (false, true, 1278)]
	{
		round_trip(nested(255, condition, in_else), steps)?;
	}
	let check = |blocks| {
		Unresolved::admit(
			nested(255, false, false),
			CompileLimits {
				blocks,
				..CompileLimits::default()
			},
		)
	};
	check(766)?;
	let usage = check(765).err().or_fail()?.resource.or_fail()?;
	verify_eq!(
		(usage.resource, usage.requested, usage.limit),
		(ResourceKind::CompileBlocks, 766, 765)
	)
}

fn logical_output(operators: usize) -> Module {
	let mut value = expression(E::Bool(true));
	for _ in 0..operators {
		value = expression(E::Unary(crate::syntax::UnaryOperator::Not, Box::new(value)));
	}
	Module {
		statements: vec![statement(S::Declare {
			name: "result".into(),
			ty: crate::syntax::Type::Scalar(crate::syntax::ScalarKind::Bool, None),
			initializer: Some(value),
			qualifier: crate::syntax::Qualifier::Output,
		})],
	}
}

#[gtest]
fn nested_negations_preserve_the_typed_result_and_step_count() -> Result<()> {
	use crate::{classical::ScalarValue, vm::ClassicalValue};
	// Entry, block, literal, output store and terminator cost five steps.
	for (n, want, steps) in [(253, false, 258), (254, true, 259)] {
		let output = round_trip(logical_output(n), steps)?;
		verify_eq!(
			output.outputs.get("result"),
			Some(&ClassicalValue::Scalar(ScalarValue::boolean(want)))
		)?;
	}
	Ok(())
}

fn refusal(
	module: Module,
	files: &std::sync::Arc<crate::semantic::template::Files>,
) -> Result<crate::semantic::SemanticError> {
	// Structural encoding alone cannot grant semantic admission.
	use crate::{semantic::stored, ssa::storage::Writer};
	let limits = CompileLimits::default();
	let mut writer = Writer::buffer(limits, 0)?;
	stored::FileOrdinals::default().write(&mut writer, files)?;
	stored::write_syntax(&mut writer, &module)?;
	let bytes = writer.finish();
	drop(module.clone());
	let original = Unresolved::admit(module, limits).err().or_fail()?;
	let restored = stored::load(&bytes, limits).err().or_fail()?;
	verify_eq!(restored, original)?;
	Ok(original)
}

#[gtest]
fn structurally_legal_last_level_still_requires_semantic_admission() -> Result<()> {
	let limits = CompileLimits::default();
	let (files, _) = super::Files::new(crate::SourceMap::default(), vec![], limits)?;
	for module in [
		nested(256, false, false),
		nested(256, false, true),
		logical_output(255),
	] {
		let usage = refusal(module, &files)?.resource.or_fail()?;
		verify_eq!(
			(usage.resource, usage.requested, usage.limit),
			(ResourceKind::SyntaxNesting, 257, 256)
		)?;
	}
	// The first child spends one node before its depth check.
	// With a zero depth budget, the root exhausts the last node first.
	let module = logical_output(1);
	for (nodes, expected) in [
		(1, ResourceKind::CompileNodes),
		(2, ResourceKind::SyntaxNesting),
	] {
		let error = Unresolved::admit(
			module.clone(),
			CompileLimits {
				nodes,
				call_depth: 0,
				..limits
			},
		)
		.err()
		.or_fail()?;
		verify_eq!(error.resource.or_fail()?.resource, expected)?;
	}
	Ok(())
}

#[gtest]
fn unused_branches_keep_the_innermost_first_error() -> Result<()> {
	use crate::{
		SourceId, SourceMap, SourceSnapshot, SourceSpan,
		semantic::ErrorKind,
		syntax::{Iterable, ScalarKind, Type},
	};
	let id = SourceId::new(u64::MAX);
	let mut map = SourceMap::default();
	map.insert(SourceSnapshot::new(id, "template", "first later"))?;
	let first = SourceSpan::location(id, 0..5)?;
	let later = SourceSpan::location(id, 6..11)?;
	let (files, _) = super::Files::new(map, vec![], CompileLimits::default())?;
	let bad = |name: &str, span| {
		statement(S::Expression(Expression {
			span: Some(span),
			kind: E::Name(name.into()),
		}))
	};
	let one = || expression(E::Number("1".into()));
	for form in 0..4 {
		let mut body = vec![bad("first", first)];
		for _ in 0..253 {
			let condition = expression(E::Bool(false));
			let kind = match form {
				0 => S::If {
					condition,
					then_body: body,
					else_body: vec![],
				},
				1 => S::While { condition, body },
				2 => S::Switch {
					selector: one(),
					cases: vec![(vec![expression(E::Number("2".into()))], body)],
					default: vec![],
				},
				_ => S::For {
					name: "i".into(),
					ty: Type::Scalar(ScalarKind::Int, None),
					iterable: Iterable::Range {
						start: one(),
						step: None,
						end: expression(E::Number("0".into())),
					},
					body,
				},
			};
			body = vec![Statement {
				kind,
				span: Some(later),
			}];
		}
		body.push(bad("later", later));
		let error = refusal(Module { statements: body }, &files)?;
		verify_eq!(error.kind, ErrorKind::UnknownSymbol)?;
		verify_eq!(error.span, Some(first))?;
	}
	Ok(())
}

#[gtest]
fn deepest_call_chain_binds_after_restore_and_a_failed_invocation() -> Result<()> {
	use crate::{
		SourceId, SourceMap, SourceSnapshot, SourceSpan,
		classical::{FloatWidth, ScalarValue},
		semantic::ErrorKind,
		ssa::Captures,
		syntax::{Parameter, Qualifier, ScalarKind, Type},
		vm::{ClassicalValue, InterpreterLimits, RunInputs, direct},
	};
	let id = SourceId::new(u64::MAX);
	let mut map = SourceMap::default();
	map.insert(SourceSnapshot::new(id, "template", "capture"))?;
	let span = SourceSpan::location(id, 0..7)?;
	let mut value = Expression {
		kind: E::Capture(0),
		span: Some(span),
	};
	let ty = Type::Scalar(ScalarKind::Float, None);
	for _ in 0..254 {
		value = expression(E::Call("identity".into(), vec![value]));
	}
	let function = statement(S::Subroutine {
		name: "identity".into(),
		parameters: vec![Parameter {
			name: "x".into(),
			ty: ty.clone(),
			mutable: false,
		}],
		result: Some(ty.clone()),
		body: vec![statement(S::Return(Some(expression(E::Name("x".into())))))],
	});
	let output = statement(S::Declare {
		name: "result".into(),
		ty,
		initializer: Some(value),
		qualifier: Qualifier::Output,
	});
	let limits = CompileLimits::default();
	let (files, remaining) = super::Files::new(map, vec![], limits)?;
	let module = Module {
		statements: vec![function, output],
	};
	let input = Unresolved::admit(module.clone(), remaining)?;
	let bytes = super::encode(&input, &files, limits)?;
	let (restored, loaded) = super::load(&bytes, limits)?;
	let float = |value| ScalarValue::floating(FloatWidth::F64, value);
	let captures = |value| Captures {
		scalars: [value].into(),
		..Captures::default()
	};
	for (template, files) in [(&input, &files), (&restored, &loaded)] {
		let bind = |value| template.invoke(&captures(value), &[], files);
		let earlier = bind(float(-0.25)?)?;
		let mismatch = bind(ScalarValue::boolean(true)).err().or_fail()?;
		verify_eq!(mismatch.kind, ErrorKind::Type)?;
		verify_eq!(files.sources().slice(mismatch.span.or_fail()?)?, "capture")?;
		for (linked, expected) in [(bind(float(0.5)?)?, 0.5), (earlier, -0.25)] {
			let out = direct::run(
				linked.verified().runnable().or_fail()?,
				&mut super::NoEffects,
				&RunInputs::default(),
				InterpreterLimits::default(),
			)?;
			verify_eq!(
				direct::run(
					restore_pair(&linked)?.runnable().or_fail()?,
					&mut super::NoEffects,
					&RunInputs::default(),
					InterpreterLimits::default()
				)?,
				out
			)?;
			verify_eq!(
				out.outputs.get("result"),
				Some(&ClassicalValue::Scalar(float(expected)?))
			)?;
		}
	}
	let bank = captures(float(0.5)?);
	check_limits(remaining, |limits| {
		Unresolved::admit(module.clone(), limits)?.invoke(&bank, &[], &files)
	})?;
	check_limits(limits, |limits| {
		let (restored, files) = super::load(&bytes, limits)?;
		restored.invoke(&bank, &[], &files)
	})
}

fn check_limits<T>(
	limits: CompileLimits,
	invoke: impl Fn(CompileLimits) -> std::result::Result<T, crate::semantic::SemanticError>,
) -> Result<()> {
	let storage_bytes = super::limits::minimum(limits.storage_bytes, |storage_bytes| {
		invoke(CompileLimits {
			storage_bytes,
			..limits
		})
	})?;
	let nodes = super::limits::minimum(limits.nodes, |nodes| {
		invoke(CompileLimits { nodes, ..limits })
	})?;
	invoke(CompileLimits {
		nodes,
		storage_bytes,
		..limits
	})?;
	Ok(())
}

#[gtest]
fn skipped_logical_operands_and_deep_builtin_arguments_are_still_checked() -> Result<()> {
	use crate::{semantic::ErrorKind, syntax::BinaryOperator};
	let (files, _) = super::Files::new(
		crate::SourceMap::default(),
		vec![],
		CompileLimits::default(),
	)?;
	for builtin in [true, false] {
		let mut value = expression(E::Name("missing".into()));
		for _ in 0..254 {
			value = expression(if builtin {
				E::Call("abs".into(), vec![value])
			} else {
				E::Binary(
					BinaryOperator::And,
					Box::new(expression(E::Bool(false))),
					Box::new(value),
				)
			});
		}
		let error = refusal(
			Module {
				statements: vec![statement(S::Expression(value))],
			},
			&files,
		)?;
		verify_eq!(error.kind, ErrorKind::UnknownSymbol)?;
	}
	Ok(())
}
