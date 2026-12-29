//! Exercise the stored bank through fresh verification and both VM paths.
use super::{Reader, Writer, call, caller, check_runs};
use crate::{
	Angle, KrausChannel, MatrixPolicy, NumericalOperator, QuantumPayload,
	classical::{FloatWidth, ScalarType, ScalarValue, Width},
	semantic::{CompileLimits, ErrorKind, SemanticError},
	ssa::{Captures, InstructionKind, RoutineAngle, VerifiedRoutineProgram},
};
use googletest::prelude::*;
use num_complex::Complex64 as C;
use std::collections::BTreeMap;

fn saved(program: &VerifiedRoutineProgram) -> Result<Vec<u8>> {
	let mut writer = Writer::buffer(CompileLimits::default(), program.retained_bytes())?;
	writer.captures(program)?;
	Ok(writer.finish())
}

fn reload(
	source: &VerifiedRoutineProgram,
	data: &[u8],
) -> std::result::Result<VerifiedRoutineProgram, SemanticError> {
	let mut reader = Reader::new(data, CompileLimits::default())?;
	let bank = reader.captures()?;
	source
		.program()
		.clone()
		.verify_with_captures(bank, reader.finish()?)
}

fn capture_caller() -> Result<crate::ssa::RoutineProgram> {
	let source = caller(Some(0.0), |table| {
		Ok(vec![RoutineAngle::Expression(Angle::parameter(
			super::formal(table)?,
		)?)])
	})?;
	let mut table = source.program().clone();
	let next = table
		.value_allocator(CompileLimits::default())?
		.allocate_linear(crate::ssa::LinearType::Order)?
		.id;
	let instructions = &mut table.blocks.first_mut().or_fail()?.instructions;
	let binding = instructions
		.last_mut()
		.or_fail()?
		.order
		.as_mut()
		.or_fail()?;
	let input = binding.input;
	binding.input = next;
	let item = instructions.first_mut().or_fail()?;
	item.order = Some(crate::ssa::Order {
		input,
		output: next,
	});
	item.kind = InstructionKind::Capture {
		index: 7,
		ty: item.results.first().or_fail()?.ty.clone(),
	};
	Ok(table)
}

#[gtest]
fn a_sparse_angle_retains_its_scalar_bits_and_all_unused_typed_inputs() -> Result<()> {
	let table = capture_caller()?;
	let zero = Angle::pi(0, 1)?;
	zero.evaluate(&BTreeMap::new())?;
	let bank = Captures {
		scalars: [
			ScalarValue::boolean(true),
			ScalarValue::bitstring("001")?,
			ScalarValue::signed(Width::new(64)?, i128::from(i64::MIN))?,
			ScalarValue::unsigned(Width::new(64)?, u64::MAX)?,
			ScalarValue::angle_bits(Width::new(17)?, 47)?,
			ScalarValue::floating(FloatWidth::F32, -0.0)?,
			ScalarValue::floating(FloatWidth::F64, 0.25)?,
			ScalarValue::floating(FloatWidth::F64, -0.0)?,
		]
		.into(),
		exact: BTreeMap::from([(6, Angle::radians(0.25)?), (7, zero.negated()?)]).into(),
		..Captures::default()
	};
	let source = table.verify_with_captures(bank, CompileLimits::default())?;
	let loaded = reload(&source, &saved(&source)?)?;
	let bank = loaded.captures();
	verify_eq!(bank.scalars, source.captures().scalars)?;
	let narrow = bank.scalars.get(5).or_fail()?;
	verify_eq!(narrow.ty(), ScalarType::Float(FloatWidth::F32))?;
	verify_eq!(narrow.to_f64()?.to_bits(), (-0.0f64).to_bits())?;
	verify_eq!(bank.exact.keys().copied().collect::<Vec<_>>(), [6, 7])?;
	verify_true!(bank.exact.get(&7).or_fail()?.is_exact())?;
	check_runs(&loaded, &[(-0.0f64).to_bits()])
}

fn with_payloads(
	payloads: impl IntoIterator<Item = (usize, QuantumPayload)>,
) -> Result<VerifiedRoutineProgram> {
	let bank = Captures {
		quantum: payloads.into_iter().collect::<BTreeMap<_, _>>().into(),
		..Captures::default()
	};
	Ok(call(vec![])?
		.program()
		.clone()
		.verify_with_captures(bank, CompileLimits::default())?)
}

fn limited(
	data: &[u8],
	max_bytes: usize,
	work: usize,
) -> std::result::Result<Captures, SemanticError> {
	let mut reader = Reader::with_matrices(
		data,
		CompileLimits::default(),
		MatrixPolicy { max_bytes },
		work,
	)?;
	let bank = reader.captures()?;
	reader.finish()?;
	Ok(bank)
}

#[gtest]
fn scalar_channels_need_each_distinct_matrix_and_one_live_gram_buffer() -> Result<()> {
	let policy = MatrixPolicy::default();
	let scalar = || NumericalOperator::from_fn(1, policy, |_, _| C::ONE);
	let channel =
		|op, tolerance| KrausChannel::new(vec![op], tolerance, policy).map(QuantumPayload::Channel);
	for (shared, needed) in [(true, 128usize), (false, 192usize)] {
		let first = scalar()?;
		let other = if shared { first.clone() } else { scalar()? };
		let source = with_payloads([
			(4, channel(first, -0.0)?),
			(usize::MAX, channel(other, 0.25)?),
		])?;
		let data = saved(&source)?;
		// Two independently checked scalar channels cost 2 × 16 × 1³.
		for (bytes, work) in [(needed.saturating_sub(1), 32), (needed, 31)] {
			let error = limited(&data, bytes, work).err().or_fail()?;
			verify_eq!(error.kind, ErrorKind::Resource)?;
		}
		let loaded = source
			.program()
			.clone()
			.verify_with_captures(limited(&data, needed, 32)?, CompileLimits::default())?;
		let bank = loaded.captures();
		let Some(QuantumPayload::Channel(a)) = bank.quantum.get(&4) else {
			return fail!("missing first channel");
		};
		let Some(QuantumPayload::Channel(b)) = bank.quantum.get(&usize::MAX) else {
			return fail!("missing sparse channel");
		};
		verify_eq!(a.tolerance().to_bits(), (-0.0f64).to_bits())?;
		verify_eq!(b.tolerance().to_bits(), 0.25f64.to_bits())?;
		verify_eq!(
			a.operators().first().or_fail()?.storage()
				== b.operators().first().or_fail()?.storage(),
			shared
		)?;
		verify_false!(loaded.requirements().channel())?;
		check_runs(&loaded, &[])?;
	}
	Ok(())
}

#[gtest]
fn edited_programs_reuse_their_sources_without_granting_native_eligibility_to_aliases() -> Result<()>
{
	let policy = MatrixPolicy::default();
	let raw = NumericalOperator::from_fn(1, policy, |_, _| C::new(-0.0, 1.0))?;
	let admitted = raw.clone().admit_unitary(-0.0, policy, 16)?;
	let channel = QuantumPayload::Channel(KrausChannel::new(vec![admitted.clone()], 0.0, policy)?);
	let original = with_payloads([
		(
			11,
			QuantumPayload::Matrix {
				matrix: raw.clone(),
				control_states: [false, true].into(),
			},
		),
		(12, channel.clone()),
	])?;
	let edited = with_payloads([
		(1, channel),
		(
			11,
			QuantumPayload::Matrix {
				matrix: admitted,
				control_states: [true, false].into(),
			},
		),
	])?;
	let mut writer = Writer::buffer(
		CompileLimits::default(),
		original
			.retained_bytes()
			.saturating_add(edited.retained_bytes()),
	)?;
	writer.captures(&original)?;
	writer.captures(&edited)?;
	let data = writer.finish();
	// One channel check and two explicit operator checks over a single allocation.
	let read = |work| -> std::result::Result<_, SemanticError> {
		let mut reader = Reader::with_matrices(
			&data,
			CompileLimits::default(),
			MatrixPolicy { max_bytes: 128 },
			work,
		)?;
		let a = reader.captures()?;
		let b = reader.captures()?;
		let limits = reader.finish()?;
		Ok((
			original.program().clone().verify_with_captures(a, limits)?,
			edited.program().clone().verify_with_captures(b, limits)?,
		))
	};
	verify_eq!(read(47).err().or_fail()?.kind, ErrorKind::Resource)?;
	let (a, b) = read(48)?;
	let mut storage = None;
	for (program, key, eligible) in [(&a, 12, false), (&b, 1, true)] {
		let bank = program.captures();
		let Some(QuantumPayload::Matrix {
			matrix,
			control_states,
		}) = bank.quantum.get(&11)
		else {
			return fail!("missing alias");
		};
		let Some(QuantumPayload::Channel(channel)) = bank.quantum.get(&key) else {
			return fail!("missing shared channel");
		};
		let op = channel.operators().first().or_fail()?;
		verify_eq!(control_states.as_ref(), [eligible, !eligible].as_slice())?;
		verify_eq!(matrix.unitary_evidence().is_some(), eligible)?;
		verify_eq!(
			op.unitary_evidence().or_fail()?.tolerance().to_bits(),
			(-0.0f64).to_bits()
		)?;
		verify_eq!(matrix.view()[(0, 0)].re.to_bits(), (-0.0f64).to_bits())?;
		verify_ne!(matrix.storage(), raw.storage())?;
		verify_eq!(op.storage(), matrix.storage())?;
		verify_eq!(
			storage.get_or_insert_with(|| matrix.storage()).clone(),
			matrix.storage()
		)?;
		check_runs(program, &[])?;
	}
	Ok(())
}

#[gtest]
fn an_edit_sharing_the_entire_bank_keeps_one_operator_check_and_new_dispatch() -> Result<()> {
	let policy = MatrixPolicy::default();
	let op = NumericalOperator::from_fn(1, policy, |_, _| C::I)?.admit_unitary(0.0, policy, 16)?;
	let source = with_payloads([(
		9,
		QuantumPayload::Matrix {
			matrix: op,
			control_states: [].into(),
		},
	)])?;
	let mut edit = source.program().clone();
	edit.routines.first_mut().or_fail()?.name = "edited".into();
	let base = CompileLimits::default();
	let edited = edit.verify_with_captures(source.captures().clone(), base)?;
	let mut writer = Writer::buffer(
		base,
		source
			.retained_bytes()
			.saturating_add(edited.retained_bytes()),
	)?;
	writer.captures(&source)?;
	writer.captures(&edited)?;
	let data = writer.finish();
	let mut reader = Reader::with_matrices(&data, base, MatrixPolicy { max_bytes: 128 }, 16)?;
	let first = reader.captures()?;
	let second = reader.captures()?;
	let limits = reader.finish()?;
	let a = source
		.program()
		.clone()
		.verify_with_captures(first, limits)?;
	let b = edited
		.program()
		.clone()
		.verify_with_captures(second, limits)?;
	let vm = crate::vm::InterpreterLimits::default();
	let dispatch = super::prepare_dispatch(a.runnable().or_fail()?, vm)?;
	let error = super::direct::run_prepared(
		b.runnable().or_fail()?,
		&dispatch,
		&mut super::Trace::default(),
		&super::RunInputs::default(),
		vm,
	)
	.err()
	.or_fail()?;
	verify_true!(matches!(
		error.cause,
		crate::vm::RuntimeCause::InvalidVerifiedProgram(_)
	))?;
	check_runs(&b, &[])
}

// Replace one unambiguous word of a valid stored record, without relying
// on the offsets or Rust representation of the other fields.
fn changed(input: &[u8], old: u64, new: u64) -> Result<Vec<u8>> {
	let mut matches = input
		.windows(8)
		.enumerate()
		.filter(|(_, w)| *w == old.to_le_bytes());
	let (idx, _) = matches.next().or_fail()?;
	verify_true!(matches.next().is_none())?;
	let mut altered = input.to_vec();
	altered
		.get_mut(idx..)
		.and_then(|tail| tail.first_chunk_mut::<8>())
		.or_fail()?
		.copy_from_slice(&new.to_le_bytes());
	Ok(altered)
}

#[gtest]
fn every_inactive_channel_is_checked_at_its_own_tolerance_before_publication() -> Result<()> {
	let policy = MatrixPolicy::default();
	let op = NumericalOperator::from_fn(1, policy, |_, _| C::from(0.99))?;
	let channel = |tolerance| {
		KrausChannel::new(vec![op.clone()], tolerance, policy).map(QuantumPayload::Channel)
	};
	let strict = channel(0.025)?;
	let program = with_payloads([
		(1_000_777, channel(0.2)?),
		(1_100_999, strict.clone()),
		(1_200_333, strict),
	])?;
	let bytes = saved(&program)?;
	let loaded = reload(&program, &bytes)?;
	verify_false!(loaded.requirements().channel())?;
	for (from, to) in [
		// The residual 1 - 0.99² is too large only for the new strict check.
		(0.025f64.to_bits(), 0.015f64.to_bits()),
		(0.025f64.to_bits(), f64::INFINITY.to_bits()),
		(0.99f64.to_bits(), 0.98f64.to_bits()),
		(0.99f64.to_bits(), f64::NAN.to_bits()),
		(1_100_999, 1_000_777),
	] {
		let altered = changed(&bytes, from, to)?;
		verify_eq!(
			reload(&program, &altered).err().or_fail()?.kind,
			ErrorKind::InvalidIr
		)?;
	}
	// The final record is a reference to a previously loaded channel.
	let mut invalid = bytes;
	invalid.last_chunk_mut::<8>().or_fail()?.fill(255);
	verify_eq!(
		reload(&program, &invalid).err().or_fail()?.kind,
		ErrorKind::InvalidIr
	)?;
	check_runs(&loaded, &[])
}

#[gtest]
fn altered_native_evidence_and_unknown_matrix_references_are_rejected() -> Result<()> {
	let policy = MatrixPolicy::default();
	let op = NumericalOperator::from_fn(1, policy, |_, _| C::from(0.875))?;
	let native = op.clone().admit_unitary(0.3, policy, 16)?;
	let raw = |matrix| QuantumPayload::Matrix {
		matrix,
		control_states: [].into(),
	};
	let program = with_payloads([(0, raw(native)), (1, raw(op))])?;
	let bytes = saved(&program)?;
	reload(&program, &bytes)?;
	// 1 - (7/8)² = 15/64, exactly. Alter one field at a time.
	for (from, to) in [(0.234_375_f64, 0.0_f64), (0.3, 0.2), (0.875, 0.25)] {
		let altered = changed(&bytes, from.to_bits(), to.to_bits())?;
		verify_eq!(
			reload(&program, &altered).err().or_fail()?.kind,
			ErrorKind::InvalidIr
		)?;
	}
	// Last operator reference precedes the evidence tag and control count.
	let mut invalid = bytes;
	invalid
		.last_chunk_mut::<17>()
		.and_then(|s| s.first_chunk_mut::<8>())
		.or_fail()?
		.fill(255);
	verify_eq!(
		reload(&program, &invalid).err().or_fail()?.kind,
		ErrorKind::InvalidIr
	)
}

#[gtest]
fn a_failed_load_between_two_scalar_bindings_keeps_the_first_publication_valid() -> Result<()> {
	let table = capture_caller()?;
	let bind = |angle: Angle| -> Result<_> {
		let mut scalars = [ScalarValue::boolean(false); 8];
		*scalars.first_mut().or_fail()? = ScalarValue::floating(FloatWidth::F32, 0.75)?;
		*scalars.last_mut().or_fail()? =
			ScalarValue::floating(FloatWidth::F64, angle.evaluate(&BTreeMap::new())?)?;
		let bank = Captures {
			scalars: scalars.into(),
			exact: BTreeMap::from([(7, angle)]).into(),
			..Captures::default()
		};
		Ok(table
			.clone()
			.verify_with_captures(bank, CompileLimits::default())?)
	};
	let left = bind(Angle::pi(1, 2)?)?;
	let right = bind(Angle::pi(-1, 2)?)?;
	let first = reload(&left, &saved(&left)?)?;
	let data = saved(&right)?;
	let narrowed = changed(&data, 0.75_f64.to_bits(), 0.75_f64.to_bits() ^ 1)?;
	verify_eq!(
		reload(&right, &narrowed).err().or_fail()?.kind,
		ErrorKind::InvalidIr
	)?;
	// Replace just the scalar capture. Its exact source still has the old sign.
	let mut mismatched = data.clone();
	let actual = (-std::f64::consts::FRAC_PI_2).to_le_bytes();
	let offset = data.windows(8).position(|w| w == actual).or_fail()?;
	mismatched
		.get_mut(offset..)
		.and_then(|s| s.first_chunk_mut::<8>())
		.or_fail()?
		.copy_from_slice(&std::f64::consts::FRAC_PI_2.to_le_bytes());
	verify_eq!(
		reload(&right, &mismatched).err().or_fail()?.kind,
		ErrorKind::InvalidIr
	)?;
	let second = reload(&right, &data)?;
	let vm = crate::vm::InterpreterLimits::default();
	let dispatch = super::prepare_dispatch(first.runnable().or_fail()?, vm)?;
	let mut trace = super::Trace::default();
	let inputs = super::RunInputs::default();
	let err = super::direct::run_prepared(
		second.runnable().or_fail()?,
		&dispatch,
		&mut trace,
		&inputs,
		vm,
	)
	.err()
	.or_fail()?;
	verify_true!(matches!(
		err.cause,
		crate::vm::RuntimeCause::InvalidVerifiedProgram(_)
	))?;
	verify_true!(trace.0.is_empty())?;
	super::direct::run_prepared(
		first.runnable().or_fail()?,
		&dispatch,
		&mut trace,
		&inputs,
		vm,
	)?;
	verify_eq!(trace.0, [std::f64::consts::FRAC_PI_2.to_bits()])?;
	check_runs(&second, &[(-std::f64::consts::FRAC_PI_2).to_bits()])
}
