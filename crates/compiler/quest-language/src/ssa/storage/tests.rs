//! Reconstructed operands at the verification, binding and execution boundaries.
mod agreement;
mod stored_captures;
mod stored_program;
use super::{Reader, Writer};
use crate::{
	Angle, GateKind,
	semantic::CompileLimits,
	ssa::{
		Block, CallModifiers, CoherentBody, Instruction, InstructionKind, LinearType, PhaseTerm,
		RepeatCount, Routine, RoutineAngle, RoutineBody, RoutineKind, RoutineProgram, Terminator,
		Type, VerifiedRoutineProgram,
	},
	vm::{
		GateRequest, InterpreterLimits, QuantumBackend, RunInputs,
		direct::{self, prepared::prepare_dispatch},
	},
};
use googletest::prelude::*;
use std::{collections::BTreeMap, io};

#[derive(Default)]
struct Trace(Vec<u64>);
impl QuantumBackend for Trace {
	type Error = io::Error;
	fn apply_gate(&mut self, request: GateRequest<'_>) -> io::Result<()> {
		if request.gate != GateKind::GlobalPhase || request.inverse || !request.controls.is_empty()
		{
			return Err(io::Error::other("unexpected gate"));
		}
		self.0
			.extend(request.parameters.iter().map(|v| v.to_bits()));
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

fn call(angles: Vec<RoutineAngle>) -> Result<VerifiedRoutineProgram> {
	caller(None, |_| Ok(angles))
}
fn phase(angles: Vec<RoutineAngle>) -> Vec<PhaseTerm> {
	angles
		.into_iter()
		.map(|angle| PhaseTerm {
			angle,
			adjoint: false,
			repeat: RepeatCount::ONE,
			before_instruction: 0,
			span: None,
		})
		.collect()
}

fn caller(
	actual: Option<f64>,
	make: impl FnOnce(&RoutineProgram) -> Result<Vec<RoutineAngle>>,
) -> Result<VerifiedRoutineProgram> {
	use crate::{
		classical::{FloatWidth, ScalarValue},
		ssa::{CallArgument, Interface, Order, Slot},
	};
	let limits = CompileLimits::default();
	let mut table = RoutineProgram::with_capacity(2, 1, 1, limits)?;
	let mut values = table.value_allocator(limits)?;
	let memory = values.allocate(Type::Memory)?;
	let order = values.allocate_linear(LinearType::Order)?;
	let token = values.allocate_linear(LinearType::Order)?;
	let entry = table.block_id(0);
	let child = table.routine_id(1);
	let mut instructions = vec![];
	let mut parameters = vec![];
	let mut arguments = vec![];
	let (after, binding_order) = if let Some(actual) = actual {
		let value = ScalarValue::floating(FloatWidth::F64, actual)?;
		let ty = Type::Scalar(value.ty());
		let id = table.slot_id(0);
		table.slots.push(Slot {
			id,
			ty: ty.clone(),
			name: "theta".into(),
			region: child,
			reference: false,
			mutable: false,
			interface: Interface::Parameter,
		});
		parameters.push(id);
		let arg = values.allocate(ty)?;
		arguments.push(CallArgument::Value(arg.id));
		instructions.push(Instruction {
			kind: InstructionKind::Constant(value),
			results: vec![arg],
			linear_operands: vec![],
			linear_results: vec![],
			order: None,
			span: None,
		});
		let after = values.allocate_linear(LinearType::Order)?.id;
		(
			after,
			Some(Order {
				input: order.id,
				output: after,
			}),
		)
	} else {
		(order.id, None)
	};
	let angles = make(&table)?;
	table.routines.push(Routine {
		id: table.entry,
		name: "main".into(),
		parameters: vec![],
		result: Type::Void,
		kind: RoutineKind::Effectful,
		body: RoutineBody::ControlFlow { entry },
	});
	table.routines.push(Routine {
		id: child,
		name: "shift".into(),
		parameters,
		result: Type::Void,
		kind: RoutineKind::Unitary,
		body: RoutineBody::Coherent(CoherentBody {
			linear_outputs: vec![token.id],
			linear_arguments: vec![token],
			phase: phase(angles),
			..CoherentBody::default()
		}),
	});
	instructions.push(Instruction {
		kind: InstructionKind::Call {
			region: child,
			arguments,
			memory: None,
			modifiers: CallModifiers::default(),
		},
		results: vec![],
		linear_operands: vec![],
		linear_results: vec![],
		order: binding_order,
		span: None,
	});
	table.blocks.push(Block {
		id: entry,
		region: table.entry,
		arguments: vec![memory.clone()],
		linear_arguments: vec![order],
		instructions,
		terminator: Some(Terminator::End { memory: memory.id }),
		linear_outputs: vec![after],
		predecessors: vec![],
		sealed: true,
	});
	Ok(table.verify(limits)?)
}

fn terms(program: &VerifiedRoutineProgram) -> Result<&[PhaseTerm]> {
	let RoutineBody::Coherent(body) = &program.program().routines.last().or_fail()?.body else {
		return Err(io::Error::other("missing child").into());
	};
	Ok(&body.phase)
}

fn check_runs(program: &VerifiedRoutineProgram, expected: &[u64]) -> Result<()> {
	check_runs_with_limits(program, expected, InterpreterLimits::default())
}

fn check_runs_with_limits(
	program: &VerifiedRoutineProgram,
	expected: &[u64],
	limits: InterpreterLimits,
) -> Result<()> {
	let run = program.runnable().or_fail()?;
	let inputs = RunInputs::default();
	let prepared = prepare_dispatch(run, limits)?;
	let mut first = Trace::default();
	let output = direct::run(run, &mut first, &inputs, limits)?;
	verify_eq!(first.0.as_slice(), expected)?;
	let mut second = Trace::default();
	verify_eq!(
		direct::run_prepared(run, &prepared, &mut second, &inputs, limits)?,
		output
	)?;
	verify_eq!(second.0.as_slice(), expected)
}

#[gtest]
fn negating_an_evaluated_exact_zero_keeps_negative_zero_on_both_walks() -> Result<()> {
	let zero = Angle::pi(0, 1)?;
	zero.evaluate(&BTreeMap::new())?;
	let original = call(vec![RoutineAngle::Expression(zero.negated()?)])?;
	let expected = [(-0.0_f64).to_bits()];
	check_runs(&original, &expected)?;
	let limits = CompileLimits::default();
	let mut writer = Writer::buffer(limits, original.retained_bytes())?;
	let RoutineAngle::Expression(source) = &terms(&original)?.first().or_fail()?.angle else {
		return fail!("expected expression");
	};
	writer.closed(source)?;
	let bytes = writer.finish();
	let mut reader = Reader::new(&bytes, limits)?;
	let loaded = reader.closed()?;
	reader.finish()?;
	let reloaded = call(vec![RoutineAngle::Expression(loaded)])?;
	check_runs(&reloaded, &expected)
}

fn closed(source: &Angle) -> Result<Angle> {
	let limits = CompileLimits::default();
	let mut writer = Writer::buffer(limits, source.retained_bytes()?)?;
	writer.closed(source)?;
	let data = writer.finish();
	let mut reader = Reader::new(&data, limits)?;
	let result = reader.closed()?;
	reader.finish()?;
	Ok(result)
}
#[gtest]
fn closed_captures_preserve_opaque_negation_affine_identity_and_underflow() -> Result<()> {
	use crate::{
		classical::{FloatWidth, ScalarValue},
		rational::RBig,
		ssa::Captures,
	};
	let tiny = Angle::rational_pi(RBig::from_parts_signed(
		1.into(),
		std::ops::Shl::shl(dashu_int::IBig::ONE, 1200usize),
	))?;
	let affine = Angle::affine(RBig::ONE, RBig::ZERO)?;
	let mut loaded = Vec::new();
	let mut expected = Vec::new();
	for (source, value) in [
		(Angle::radians(0.0)?.negated()?, -0.0_f64),
		(Angle::radians(-0.0)?, -0.0),
		(affine, 1.0),
		(tiny.clone(), 0.0),
		(tiny.negated()?, -0.0),
	] {
		let saved = closed(&source)?;
		verify_true!(saved.equivalent_checked(&source)?)?;
		verify_eq!(
			saved.evaluate_target(&BTreeMap::new())?.1,
			source.evaluate_target(&BTreeMap::new())?.1
		)?;
		let bank = Captures {
			scalars: [ScalarValue::floating(FloatWidth::F64, value)?].into(),
			exact: BTreeMap::from([(0, saved.clone())]).into(),
			..Captures::default()
		};
		call(vec![])?
			.program()
			.clone()
			.verify_with_captures(bank, CompileLimits::default())?;
		loaded.push(RoutineAngle::Expression(saved));
		expected.push(value.to_bits());
	}
	check_runs(&call(loaded)?, &expected)
}

#[gtest]
fn bound_operands_keep_their_original_target_and_executed_bits() -> Result<()> {
	use crate::BoundAngleTarget::{AffinePi, DyadicRadians, RationalPi};
	let cases = [
		(-0.0, None),
		(
			-0.0,
			Some(DyadicRadians {
				bits: (-0.0_f64).to_bits(),
			}),
		),
		(
			std::f64::consts::FRAC_PI_2,
			Some(RationalPi {
				numerator: 2.into(),
				denominator: 4.into(),
			}),
		),
		(
			std::f64::consts::FRAC_PI_2,
			Some(AffinePi {
				radians_numerator: 0.into(),
				radians_denominator: 10.into(),
				pi_numerator: 2.into(),
				pi_denominator: 4.into(),
			}),
		),
		(
			-0.0,
			Some(RationalPi {
				numerator: 0.into(),
				denominator: 1.into(),
			}),
		),
		(
			-0.0,
			Some(RationalPi {
				numerator: (-1).into(),
				denominator: std::ops::Shl::shl(dashu_int::IBig::ONE, 16_383usize),
			}),
		),
	];
	let original = call(
		cases
			.iter()
			.cloned()
			.map(|(radians, target)| RoutineAngle::Bound { radians, target })
			.collect(),
	)?;
	let limits = CompileLimits::default();
	let mut writer = Writer::buffer(limits, original.retained_bytes())?;
	for term in terms(&original)? {
		let RoutineAngle::Bound { radians, target } = &term.angle else {
			return fail!("bound phase expected");
		};
		writer.bound(*radians, target.as_ref())?;
	}
	let bytes = writer.finish();
	let mut reader = Reader::new(&bytes, limits)?;
	let mut loaded = Vec::new();
	for (_, expected) in &cases {
		let (radians, target) = reader.bound()?;
		verify_eq!(&target, expected)?;
		loaded.push(RoutineAngle::Bound { radians, target });
	}
	reader.finish()?;
	check_runs(&call(loaded)?, &cases.map(|(value, _)| value.to_bits()))
}

fn formal(table: &RoutineProgram) -> Result<crate::ParameterId> {
	Ok(table.angle_parameter(table.slot_id(0))?)
}

#[gtest]
fn cancelled_formals_are_reowned_and_still_fail_before_the_first_phase() -> Result<()> {
	use crate::{classical::ValueError, vm::RuntimeCause};
	let original = caller(Some(f64::MAX), |table| {
		let theta = Angle::parameter(formal(table)?)?;
		let large = theta.scaled_ratio(2.into(), 1.into())?;
		Ok(vec![
			RoutineAngle::Expression(theta.negated()?),
			RoutineAngle::Expression(large.added(&large.negated()?)?),
		])
	})?;
	let mut writer = Writer::buffer(CompileLimits::default(), original.retained_bytes())?;
	for term in terms(&original)? {
		let RoutineAngle::Expression(value) = &term.angle else {
			return fail!("expected symbolic term");
		};
		writer.expression(value, original.program())?;
	}
	let bytes = writer.finish();
	let reload = |actual| {
		caller(Some(actual), |table| {
			let mut reader = Reader::new(&bytes, CompileLimits::default())?;
			let first = reader.expression(table)?;
			let cancelled = reader.expression(table)?;
			reader.finish()?;
			let id = formal(table)?;
			verify_ne!(id, formal(original.program())?)?;
			verify_eq!(cancelled.parameters()?, vec![id])?;
			verify_true!(cancelled.evaluate(&BTreeMap::new()).is_err())?;
			verify_true!(
				cancelled
					.substitute(&BTreeMap::from([(id, Angle::radians(0.5)?)]), id.owner())
					.is_err()
			)?;
			let replacement = BTreeMap::from([(id, Angle::pi(1, 4)?)]);
			verify_true!(cancelled.substitute(&replacement, id.owner())?.is_zero())?;
			Ok(vec![
				RoutineAngle::Expression(first),
				RoutineAngle::Expression(cancelled),
			])
		})
	};
	check_runs(&reload(0.25)?, &[(-0.25_f64).to_bits(), 0])?;
	let loaded = reload(f64::MAX)?;
	for program in [&original, &loaded] {
		let run = program.runnable().or_fail()?;
		let limits = InterpreterLimits::default();
		let inputs = RunInputs::default();
		let prepared = prepare_dispatch(run, limits)?;
		for replay in [false, true] {
			let mut trace = Trace::default();
			let err = if replay {
				direct::run_prepared(run, &prepared, &mut trace, &inputs, limits)
			} else {
				direct::run(run, &mut trace, &inputs, limits)
			}
			.err()
			.or_fail()?;
			verify_true!(matches!(
				err.cause,
				RuntimeCause::Value(ValueError::NonFinite)
			))?;
			verify_true!(trace.0.is_empty())?;
		}
	}
	Ok(())
}

#[gtest]
fn an_independent_writer_can_stream_the_same_shared_sources_into_a_digest() -> Result<()> {
	use sha2::{Digest, Sha256};
	struct DigestSink(Sha256);
	impl io::Write for DigestSink {
		fn write(&mut self, data: &[u8]) -> io::Result<usize> {
			self.0.update(data);
			Ok(data.len())
		}
		fn flush(&mut self) -> io::Result<()> {
			Ok(())
		}
	}
	let build = || {
		let mut term = Angle::pi(1, 2)?;
		for _ in 0..10 {
			term = term.added(&term)?;
		}
		Ok::<_, crate::angle::Error>(term)
	};
	let angle = build()?;
	let limits = CompileLimits::default();
	let write = |value: &Angle| -> Result<Vec<u8>> {
		let mut output = Writer::buffer(limits, value.retained_bytes()?)?;
		output.closed(value)?;
		output.closed(value)?;
		Ok(output.finish())
	};
	let data = write(&angle)?;
	// 2,047 logical source nodes and two uses fit below one KiB.
	verify_true!(data.len() < 1024)?;
	let mut reader = Reader::new(&data, limits)?;
	let first = reader.closed()?;
	let second = reader.closed()?;
	reader.finish()?;
	let mut hash = DigestSink(Sha256::new());
	let mut writer = Writer::stream(&mut hash, limits, angle.retained_bytes()?)?;
	writer.closed(&first)?;
	writer.closed(&second)?;
	writer.finish();
	verify_eq!(hash.0.finalize(), Sha256::digest(&data))?;
	verify_eq!(write(&build()?)?, data)?;
	check_runs(
		&call(vec![
			RoutineAngle::Expression(first),
			RoutineAngle::Expression(second),
		])?,
		&[(std::f64::consts::PI * 512.0).to_bits(); 2],
	)
}

#[gtest]
fn maximum_depth_sources_release_shared_children_even_after_a_rejected_load() -> Result<()> {
	let mut expression = Angle::pi(0, 1)?;
	for _ in 1..16_384 {
		expression = expression.scaled_ratio(1.into(), 1.into())?;
	}
	let mut writer = Writer::buffer(CompileLimits::default(), expression.retained_bytes()?)?;
	writer.closed(&expression)?;
	writer.closed(&expression)?;
	let bytes = writer.finish();
	let (_, truncated) = bytes.split_last().or_fail()?;
	let mut reader = Reader::new(truncated, CompileLimits::default())?;
	let retained = reader.closed()?;
	verify_true!(reader.closed().is_err())?;
	drop(reader);
	verify_true!(retained.is_zero())?;
	let restored = closed(&expression)?;
	// At 16,384 source nodes the caller's binding scratch alone fills
	// the default 64 MiB, before the angle and dispatch are admitted.
	let limits = InterpreterLimits {
		storage_bytes: 96 * 1024 * 1024,
		..InterpreterLimits::default()
	};
	for angle in [expression, restored] {
		let program = call(vec![RoutineAngle::Expression(angle)])?;
		let run = program.runnable().or_fail()?;
		let default = InterpreterLimits::default();
		let mut trace = Trace::default();
		let error = direct::run(run, &mut trace, &RunInputs::default(), default)
			.err()
			.or_fail()?;
		verify_true!(matches!(error.cause, crate::vm::RuntimeCause::StorageLimit))?;
		verify_true!(trace.0.is_empty())?;
		let error = prepare_dispatch(run, default).err().or_fail()?;
		verify_true!(matches!(error.cause, crate::vm::RuntimeCause::StorageLimit))?;
		check_runs_with_limits(&program, &[0], limits)?;
	}
	Ok(())
}

#[gtest]
fn a_shared_wide_coefficient_is_charged_for_every_logical_replay() -> Result<()> {
	let denominator = std::ops::Shl::shl(dashu_int::IBig::ONE, 8191usize);
	let wide = Angle::rational_pi(crate::rational::RBig::from_parts_signed(
		1.into(),
		denominator,
	))?;
	let mut term = wide.added(&wide.negated()?)?;
	for _ in 0..4 {
		term = term.added(&term)?;
	}
	// The cancellation is stored once. Cold conversion must still inspect
	// both 128-limb operands on every one of the sixteen visits.
	let limits = CompileLimits {
		nodes: 8_000_000,
		..CompileLimits::default()
	};
	let mut writer = Writer::buffer(limits, term.retained_bytes()?)?;
	writer.closed(&term)?;
	let bytes = writer.finish();
	verify_true!(Reader::new(&bytes, limits)?.closed()?.is_zero())?;
	let short = CompileLimits {
		nodes: 500_000,
		..limits
	};
	let error = Reader::new(&bytes, short)?.closed().err().or_fail()?;
	verify_eq!(error.kind, crate::semantic::ErrorKind::Resource)
}

#[gtest]
fn work_and_live_storage_have_exact_cutoffs_across_the_verification_handoff() -> Result<()> {
	use crate::semantic::ErrorKind;
	let base = CompileLimits::default();
	let angle = Angle::pi(1, 4)?;
	let live = angle.retained_bytes()?;
	let write = |limits| -> super::Result<Vec<u8>> {
		let mut writer = Writer::buffer(limits, live)?;
		writer.closed(&angle)?;
		Ok(writer.finish())
	};
	let bytes = write(base)?;
	let read = |limits| -> super::Result<_> {
		let mut reader = Reader::new(&bytes, limits)?;
		let result = reader.closed()?;
		Ok((result, reader.finish()?))
	};
	let (loaded, remaining) = read(base)?;
	verify_eq!(
		remaining.storage_bytes,
		base.storage_bytes.checked_sub(bytes.len()).or_fail()?
	)?;
	verify_lt!(remaining.nodes, base.nodes)?;
	let original = call(vec![RoutineAngle::Expression(loaded)])?;
	original.program().clone().verify(remaining)?;
	for writing in [true, false] {
		for storage in [true, false] {
			let try_at = |limit| {
				let limits = if storage {
					CompileLimits {
						storage_bytes: limit,
						..base
					}
				} else {
					CompileLimits {
						nodes: limit,
						..base
					}
				};
				if writing {
					write(limits).map(drop)
				} else {
					read(limits).map(drop)
				}
			};
			let mut low = 0usize;
			let mut high = if storage {
				base.storage_bytes
			} else {
				base.nodes
			};
			while low < high {
				let mid = low.midpoint(high);
				if try_at(mid).is_ok() {
					high = mid;
				} else {
					low = mid.saturating_add(1);
				}
			}
			try_at(high)?;
			verify_eq!(
				try_at(high.checked_sub(1).or_fail()?).err().or_fail()?.kind,
				ErrorKind::Resource
			)?;
		}
	}
	Ok(())
}

#[gtest]
fn a_closed_angle_rejects_cyclic_or_unknown_references_and_a_wrong_underflow_sign() -> Result<()> {
	let denominator = std::ops::Shl::shl(dashu_int::IBig::ONE, 1200usize);
	let angle = Angle::rational_pi(crate::rational::RBig::from_parts_signed(
		1.into(),
		denominator,
	))?
	.negated()?;
	let limits = CompileLimits::default();
	let mut writer = Writer::buffer(limits, angle.retained_bytes()?)?;
	writer.closed(&angle)?;
	let data = writer.finish();
	let read = |bytes: &[u8]| -> super::Result<Angle> {
		let mut reader = Reader::new(bytes, limits)?;
		let angle = reader.closed()?;
		reader.finish()?;
		Ok(angle)
	};
	check_runs(
		&call(vec![RoutineAngle::Expression(read(&data)?)])?,
		&[(-0.0_f64).to_bits()],
	)?;
	// A closed record starts with a tag and execution word. This one
	// ends with a negation's operand followed by the root tag and ordinal.
	let child = data.len().checked_sub(17).or_fail()?;
	let root = data.len().checked_sub(8).or_fail()?;
	for (offset, replacement) in [(child, 1), (root, u64::MAX), (1, 0)] {
		let mut changed = data.clone();
		changed
			.get_mut(offset..)
			.and_then(|suffix| suffix.first_chunk_mut::<8>())
			.or_fail()?
			.copy_from_slice(&replacement.to_le_bytes());
		verify_eq!(
			read(&changed).err().or_fail()?.kind,
			crate::semantic::ErrorKind::InvalidIr
		)?;
	}
	Ok(())
}

#[gtest]
fn shared_formals_rebind_to_the_weighted_sum_of_the_call_arguments() -> Result<()> {
	use proptest::{
		prelude::*,
		test_runner::{Config, RngAlgorithm, TestRng, TestRunner},
	};
	let mut runner = TestRunner::new_with_rng(
		Config {
			cases: 48,
			failure_persistence: None,
			..Config::default()
		},
		TestRng::deterministic_rng(RngAlgorithm::ChaCha),
	);
	let cases = (any::<i16>(), prop::collection::vec(-8i8..=8, 1..=8));
	runner.run(&cases, |(value, weights)| {
		check_weighted_sum(value, &weights).map_err(|e| TestCaseError::fail(e.to_string()))
	})?;
	Ok(())
}

fn check_weighted_sum(value: i16, weights: &[i8]) -> Result<()> {
	let actual = f64::from(value) / 16.0;
	let original = caller(Some(actual), |table| {
		let theta = Angle::parameter(formal(table)?)?;
		let mut total = theta.added(&theta.negated()?)?;
		for &weight in weights {
			total = total.added(&theta.scaled_ratio(weight.into(), 8.into())?)?;
		}
		Ok(vec![RoutineAngle::Expression(total)])
	})?;
	let limits = CompileLimits::default();
	let mut writer = Writer::buffer(limits, original.retained_bytes())?;
	let RoutineAngle::Expression(source) = &terms(&original)?.first().or_fail()?.angle else {
		return fail!("expected a formal expression");
	};
	writer.expression(source, original.program())?;
	let bytes = writer.finish();
	let restored = caller(Some(actual), |table| {
		let mut reader = Reader::new(&bytes, limits)?;
		let angle = reader.expression(table)?;
		reader.finish()?;
		verify_eq!(angle.parameters()?, vec![formal(table)?])?;
		Ok(vec![RoutineAngle::Expression(angle)])
	})?;
	// Inputs in sixteenths times weights in eighths. The integer product
	// fits in 22 bits, so the reference has no binary64 rounding error.
	let weight: i32 = weights.iter().copied().map(i32::from).sum();
	let units = i32::from(value).checked_mul(weight).or_fail()?;
	let expected = [(f64::from(units) / 128.0).to_bits()];
	check_runs(&original, &expected)?;
	check_runs(&restored, &expected)
}
