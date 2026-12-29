//! Whole streams exercised through independently checked, runnable entries.
use super::{Reader, Writer, caller, check_runs, formal};
use crate::routine::inspect::{Checked, Digest};
use crate::{
	Angle,
	classical::{FloatWidth, ScalarValue},
	semantic::{CompileLimits, SemanticError},
	ssa::{InstructionKind, RoutineAngle, VerifiedRoutineProgram},
};
use googletest::prelude::*;

#[gtest]
fn edited_actuals_share_source_expressions_but_bind_to_fresh_local_formals() -> Result<()> {
	let limits = CompileLimits::default();
	let original = caller(Some(-0.0), |p| {
		Ok(vec![RoutineAngle::Expression(Angle::parameter(formal(
			p,
		)?)?)])
	})?;
	let mut changed = original.program().clone();
	let constant = changed
		.blocks
		.first_mut()
		.or_fail()?
		.instructions
		.first_mut()
		.or_fail()?;
	constant.kind = InstructionKind::Constant(ScalarValue::floating(FloatWidth::F64, 0.625)?);
	let changed = changed.verify_with_captures(original.captures().clone(), limits)?;
	let together = |right| -> Result<_> {
		let mut digest = Digest::default();
		digest.checked(
			[Checked::program(&original), Checked::program(right)],
			limits,
		)?;
		Ok(digest.finalize())
	};
	// Re-publication and an edit each change the source/execution pair.
	let copy = original
		.program()
		.clone()
		.verify_with_captures(original.captures().clone(), limits)?;
	verify_ne!(together(&original)?, together(&copy)?)?;
	verify_ne!(together(&copy)?, together(&changed)?)?;
	let mut writer = Writer::buffer(
		limits,
		original
			.retained_bytes()
			.saturating_add(changed.retained_bytes()),
	)?;
	writer.program(&original)?;
	writer.program(&changed)?;
	let data = writer.finish();
	let mut reader = Reader::new(&data, limits)?;
	let a = reader.program()?;
	let b = reader.program()?;
	let remaining = reader.finish()?;
	let loaded = a.verify(remaining)?;
	let edited = b.verify(remaining)?;
	verify_ne!(loaded.program().id, original.program().id)?;
	verify_ne!(loaded.program().id, edited.program().id)?;
	check_runs(&loaded, &[(-0.0f64).to_bits()])?;
	check_runs(&edited, &[0.625f64.to_bits()])
}

fn saved(program: &VerifiedRoutineProgram) -> Result<Vec<u8>> {
	let mut writer = Writer::buffer(CompileLimits::default(), program.retained_bytes())?;
	writer.program(program)?;
	Ok(writer.finish())
}

fn checked_matrix() -> Result<VerifiedRoutineProgram> {
	use crate::{
		MatrixPolicy, NumericalOperator, QuantumPayload,
		ssa::{Captures, CoherentInstruction, CoherentOperation, RoutineBody, RoutineKind},
	};
	let mut table = super::call(vec![])?.program().clone();
	let row = table.routines.last_mut().or_fail()?;
	row.kind = RoutineKind::Numerical;
	let RoutineBody::Coherent(body) = &mut row.body else {
		return Err(std::io::Error::other("missing numerical body").into());
	};
	let policy = MatrixPolicy::default();
	let matrix =
		NumericalOperator::from_fn(1, policy, |_, _| num_complex::Complex64::new(0.625, 0.75))?;
	let admission = matrix.check_unitary(0.0625, policy)?;
	body.instructions.push(CoherentInstruction {
		operation: CoherentOperation::Matrix {
			capture: 7,
			admission,
		},
		modifiers: crate::ssa::CallModifiers::default(),
		linear_operands: vec![],
		linear_results: vec![],
		span: None,
	});
	// Leave the checked use in an inactive definition.
	table.blocks.first_mut().or_fail()?.instructions.clear();
	let payload = QuantumPayload::Matrix {
		matrix,
		control_states: [].into(),
	};
	let captures = Captures {
		quantum: std::collections::BTreeMap::from([(7, payload)]).into(),
		..Captures::default()
	};
	Ok(table.verify_with_captures(captures, CompileLimits::default())?)
}

#[gtest]
fn even_unused_coherent_matrices_need_a_fresh_gram_product_and_one_buffer() -> Result<()> {
	let bytes = saved(&checked_matrix()?)?;
	let reload = |data: &[u8], max_bytes, work| -> std::result::Result<_, SemanticError> {
		let mut reader = Reader::with_matrices(
			data,
			CompileLimits::default(),
			crate::MatrixPolicy { max_bytes },
			work,
		)?;
		reader.program()?.verify(reader.finish()?)
	};
	let owner = reload(&bytes, 128, 16)?;
	check_runs(&owner, &[])?;
	for (memory, work) in [(127, 16), (128, 15)] {
		let error = reload(&bytes, memory, work).err().or_fail()?;
		verify_eq!(error.kind, crate::semantic::ErrorKind::Resource)?;
	}
	// 1 - |5/8 + 3i/4|² = 3/64. Damage the matrix, the tolerance, or
	// the residual in turn, keeping the original verified table untouched.
	for (from, to) in [(0.625_f64, 0.125_f64), (0.0625, -1.0), (0.046_875, 0.0)] {
		let mut changed = bytes.clone();
		let offset = changed
			.windows(8)
			.position(|w| w == from.to_le_bytes())
			.or_fail()?;
		changed
			.get_mut(offset..)
			.and_then(|s| s.get_mut(..8))
			.or_fail()?
			.copy_from_slice(&to.to_le_bytes());
		let error = reload(&changed, 128, 16).err().or_fail()?;
		verify_eq!(error.kind, crate::semantic::ErrorKind::InvalidIr)?;
	}
	Ok(())
}

fn reload(
	data: &[u8],
	limits: CompileLimits,
) -> std::result::Result<VerifiedRoutineProgram, SemanticError> {
	let mut reader = Reader::new(data, limits)?;
	reader.program()?.verify(reader.finish()?)
}

fn dormant(kind: crate::ssa::RoutineKind, child: usize) -> Result<VerifiedRoutineProgram> {
	use crate::ssa::{
		CoherentBody, CoherentInstruction, CoherentOperation, LinearType, Routine, RoutineBinding,
		RoutineBody, RoutineKind, Type,
	};
	let limits = CompileLimits::default();
	let mut p = super::call(vec![])?.program().clone();
	let mut ids = p.value_allocator(limits)?;
	for (name, claim) in [("alternate", RoutineKind::Numerical), ("unused", kind)] {
		let token = ids.allocate_linear(LinearType::Order)?;
		let mut body = CoherentBody {
			linear_outputs: vec![token.id],
			linear_arguments: vec![token],
			..CoherentBody::default()
		};
		if name == "unused" {
			body.instructions.push(CoherentInstruction {
				linear_operands: vec![],
				linear_results: vec![],
				span: None,
				modifiers: crate::ssa::CallModifiers::default(),
				operation: CoherentOperation::Call(RoutineBinding {
					routine: p.routine_id(child),
					wires: vec![],
					angles: vec![],
				}),
			});
		}
		p.routines.push(Routine {
			id: p.routine_id(p.routines.len()),
			name: name.into(),
			parameters: vec![],
			result: Type::Void,
			kind: claim,
			body: RoutineBody::Coherent(body),
		});
	}
	Ok(p.verify(limits)?)
}

#[gtest]
fn a_single_corrupted_unused_call_cannot_forge_a_kind_or_form_a_cycle() -> Result<()> {
	use crate::ssa::RoutineKind::{Numerical, Unitary};
	let limits = CompileLimits::default();
	let source = dormant(Numerical, 1)?;
	let base = saved(&source)?;
	// Use two valid alternatives to locate the two independent fields.
	let other = saved(&dormant(Numerical, 2)?)?;
	let stronger = saved(&dormant(Unitary, 1)?)?;
	for valid in [&base, &other, &stronger] {
		check_runs(&reload(valid, limits)?, &[])?;
	}
	let offset = |changed: &[u8]| base.iter().zip(changed).position(|(a, b)| a != b);
	let child = offset(&other).or_fail()?;
	let kind = offset(&stronger).or_fail()?;
	let mut forged = other.clone();
	*forged.get_mut(kind).or_fail()? = *stronger.get(kind).or_fail()?;
	verify_true!(reload(&forged, limits).is_err())?;
	// Entry 3 calls itself or an unknown routine.
	for invalid in [3, u8::MAX] {
		let mut broken = base.clone();
		*broken.get_mut(child).or_fail()? = invalid;
		verify_true!(reload(&broken, limits).is_err())?;
	}
	let mut stream = Vec::new();
	let mut writer = Writer::stream(&mut stream, limits, source.retained_bytes())?;
	writer.program(&source)?;
	verify_eq!(stream, saved(&reload(&base, limits)?)?)?;
	verify_ne!(stream, other)?;
	verify_ne!(stream, stronger)?;
	Ok(())
}

#[gtest]
fn table_lengths_are_bounded_before_reservation_and_verification() -> Result<()> {
	use crate::semantic::ErrorKind;
	let source = dormant(crate::ssa::RoutineKind::Numerical, 1)?;
	let bytes = saved(&source)?;
	let limits = CompileLimits::default();
	for length in 0..bytes.len() {
		verify_true!(reload(bytes.get(..length).or_fail()?, limits).is_err())?;
	}
	let mut trailing = bytes.clone();
	trailing.push(0);
	verify_true!(reload(&trailing, limits).is_err())?;
	// Empty bank (four words), entry, then slot, routine and block counts.
	for word in 5usize..=7 {
		let mut huge = bytes.clone();
		huge.as_chunks_mut::<8>()
			.0
			.get_mut(word)
			.or_fail()?
			.copy_from_slice(&u64::MAX.to_le_bytes());
		verify_eq!(
			reload(&huge, limits).err().or_fail()?.kind,
			ErrorKind::Resource
		)?;
	}
	for storage in [false, true] {
		let attempt = |limit| {
			let bound = if storage {
				CompileLimits {
					storage_bytes: limit,
					..limits
				}
			} else {
				CompileLimits {
					nodes: limit,
					..limits
				}
			};
			reload(&bytes, bound)
		};
		let mut lo = 0usize;
		let mut hi = if storage {
			limits.storage_bytes
		} else {
			limits.nodes
		};
		while lo < hi {
			let mid = lo.midpoint(hi);
			if attempt(mid).is_ok() {
				hi = mid;
			} else {
				lo = mid.saturating_add(1);
			}
		}
		check_runs(&attempt(hi)?, &[])?;
		verify_eq!(
			attempt(hi.checked_sub(1).or_fail()?).err().or_fail()?.kind,
			ErrorKind::Resource
		)?;
	}
	Ok(())
}

#[gtest]
fn agreement_uses_local_source_ordinals_and_preserves_ranges() -> Result<()> {
	use crate::{SourceId, SourceSnapshot};
	let compiled = |number, offset| -> Result<_> {
		let source = SourceSnapshot::new(SourceId::new(number), format!("source-{number}"), "abc");
		let mut table = caller(None, |_| Ok(Vec::new()))?.program().clone();
		table
			.blocks
			.first_mut()
			.or_fail()?
			.instructions
			.first_mut()
			.or_fail()?
			.span = Some(source.span(offset..offset.checked_add(1).or_fail()?)?);
		Ok(table.verify(CompileLimits::default())?)
	};
	let compare = |program: &VerifiedRoutineProgram| -> Result<_> {
		let mut digest = Digest::default();
		digest.checked([Checked::program(program)], CompileLimits::default())?;
		Ok(digest.finalize())
	};
	let first = compiled(5, 0)?;
	let independent = compiled(97, 0)?;
	verify_ne!(saved(&first)?, saved(&independent)?)?;
	verify_eq!(compare(&first)?, compare(&independent)?)?;
	verify_ne!(compare(&first)?, compare(&compiled(5, 1)?)?)?;
	Ok(())
}

#[gtest]
fn agreement_compares_checked_angles_with_only_traversal_scratch() -> Result<()> {
	let compare = |angle| -> Result<_> {
		let program = caller(None, |_| Ok(vec![RoutineAngle::Expression(angle)]))?;
		let limits = CompileLimits {
			storage_bytes: 16 * 1024,
			..CompileLimits::default()
		};
		let mut digest = Digest::default();
		digest.checked([Checked::program(&program)], limits)?;
		Ok(digest.finalize())
	};
	let exact = compare(Angle::pi(1, 4)?)?;
	verify_eq!(exact, compare(Angle::pi(1, 4)?)?)?;
	verify_ne!(
		exact,
		compare(Angle::radians(std::f64::consts::FRAC_PI_4)?)?
	)?;
	verify_ne!(exact, compare(Angle::pi(1, 8)?)?)?;
	verify_ne!(
		compare(Angle::radians(-0.0)?)?,
		compare(Angle::radians(0.0)?)?
	)
}

#[gtest]
fn agreement_preserves_shared_parameter_leaves_across_separate_formal_tables() -> Result<()> {
	use crate::ssa::RoutineBody;
	let original = caller(Some(0.5), |table| {
		Ok(vec![RoutineAngle::Expression(Angle::parameter(formal(
			table,
		)?)?)])
	})?;
	let RoutineAngle::Expression(argument) = &super::terms(&original)?.first().or_fail()?.angle
	else {
		return fail!("expected an open angle");
	};
	let compare = |replacement| -> Result<_> {
		let mut table = original.program().clone();
		let RoutineBody::Coherent(body) = &mut table.routines.last_mut().or_fail()?.body else {
			return Err(std::io::Error::other("expected a coherent definition").into());
		};
		body.phase.first_mut().or_fail()?.angle = RoutineAngle::Expression(replacement);
		let limits = CompileLimits::default();
		let edited = table.verify_with_captures(original.captures().clone(), limits)?;
		check_runs(&edited, &[0.5_f64.to_bits()])?;
		let mut digest = Digest::default();
		digest.checked(
			[Checked::program(&original), Checked::program(&edited)],
			limits,
		)?;
		Ok((saved(&edited)?, digest.finalize()))
	};
	// Double negation makes a new wrapper over the original parameter leaf.
	let shared = compare(argument.negated()?.negated()?)?;
	let rebuilt = compare(Angle::parameter(formal(original.program())?)?)?;
	verify_eq!(shared.0, rebuilt.0)?;
	verify_ne!(shared.1, rebuilt.1)
}
