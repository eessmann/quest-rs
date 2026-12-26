//! Compare backend requests, including lane order and dispatch identity.
use super::{Interpreter, prepare_dispatch};
use crate::{
	GateKind,
	classical::{FloatWidth, ScalarValue, Width},
	semantic::{
		CompileLimits,
		builder::{Builder, Int, Modifier},
	},
	vm::{
		ClassicalValue, DispatchId, GateRequest, InterpreterLimits, QuantumBackend, QuantumControl,
		RunInputs, RuntimeCause, reference,
	},
};
use googletest::prelude::*;
use std::convert::Infallible;

#[derive(Debug, PartialEq)]
enum Event {
	Oracle(usize, Vec<usize>, Vec<QuantumControl>, bool),
	Payload(usize, Vec<usize>),
	Barrier(Vec<usize>),
	Reset(usize),
}

type Gate = (GateKind, Vec<u64>, Vec<usize>, Vec<QuantumControl>, bool);

#[derive(Default)]
struct Backend {
	gates: Vec<Gate>,
	prepared: Vec<DispatchId>,
	events: Vec<Event>,
}

impl QuantumBackend for Backend {
	type Error = Infallible;
	const ORACLE: Option<crate::vm::OracleHandler<Self>> = Some(|backend, r| {
		backend.events.push(Event::Oracle(
			r.capture,
			r.targets.to_vec(),
			r.controls.to_vec(),
			r.adjoint,
		));
		Ok(())
	});
	const PAYLOAD: Option<crate::vm::PayloadHandler<Self>> = Some(|backend, capture, wires| {
		backend.events.push(Event::Payload(capture, wires.to_vec()));
		Ok(())
	});
	fn apply_prepared_gate(
		&mut self,
		id: DispatchId,
		request: GateRequest<'_>,
	) -> std::result::Result<(), Self::Error> {
		self.prepared.push(id);
		self.apply_gate(request)
	}
	fn apply_gate(&mut self, r: GateRequest<'_>) -> std::result::Result<(), Self::Error> {
		self.gates.push((
			r.gate,
			r.parameters.iter().map(|v| v.to_bits()).collect(),
			r.targets.to_vec(),
			r.controls.to_vec(),
			r.inverse,
		));
		Ok(())
	}
	fn measure(&mut self, _: usize) -> std::result::Result<bool, Self::Error> {
		Ok(false)
	}
	fn reset(&mut self, wire: usize) -> std::result::Result<(), Self::Error> {
		self.events.push(Event::Reset(wire));
		Ok(())
	}
	fn barrier(&mut self, wires: &[usize]) -> std::result::Result<(), Self::Error> {
		self.events.push(Event::Barrier(wires.to_vec()));
		Ok(())
	}
}

#[gtest]
fn replays_static_lanes_after_a_dynamic_selection_and_preserves_phase_and_steps() -> Result<()> {
	let mut b = Builder::new()?;
	let i = b.input::<Int<64>>("i")?;
	let q = b.qubit("q", 2)?;
	let control = b.qubit("c", 1)?;
	let angle = [b.capture(0)?];
	b.gate(GateKind::X, &[], &[b.index(&q, &b.read(&i)?)?])?;
	b.gate(GateKind::GlobalPhase, &angle, &[])?;
	b.gate_with_modifiers(
		GateKind::H,
		&[],
		std::slice::from_ref(&q),
		&[Modifier::Power(b.integer(0)?)],
	)?;
	b.gate_with_modifiers(
		GateKind::Rx,
		&angle,
		&[control, q],
		&[
			Modifier::Power(b.integer(-2)?),
			Modifier::Control {
				positive: false,
				count: 1,
			},
		],
	)?;
	let compile = CompileLimits::default();
	let original = b.finish(compile)?.into_ssa()?;
	let program = original.clone().into_linear(compile)?.verify(compile)?;
	let limits = InterpreterLimits::default();
	let captures = [ScalarValue::floating(FloatWidth::F64, -0.)?];
	let mut inputs = RunInputs::default();
	inputs.insert(
		"i",
		ClassicalValue::Scalar(ScalarValue::signed(Width::new(64)?, -1)?),
	)?;
	let mut expected = Backend::default();
	let output = reference::run(
		original.program(),
		&mut expected,
		&inputs,
		&captures,
		limits,
	)?;
	let prepared = prepare_dispatch(&program, &captures, limits)?;
	verify_eq!(prepared.occurrences(), 3)?;
	let ids = prepared.gates().map(|(id, _)| id).collect::<Vec<_>>();
	verify_eq!(ids.len(), 5)?;
	verify_true!(ids.iter().zip(ids.iter().skip(1)).all(|(a, b)| a < b))?;
	let next = prepare_dispatch(&program, &captures, limits)?;
	verify_true!(next.gates().all(|(id, _)| !ids.contains(&id)))?;
	let vm = Interpreter::default();
	let mut direct = Backend::default();
	verify_eq!(vm.run(&program, &mut direct, &inputs, &captures)?, output)?;
	verify_eq!(direct.gates, expected.gates)?;
	let cloned = prepared.clone();
	for dispatch in [&prepared, &cloned] {
		let mut replay = Backend::default();
		verify_eq!(
			vm.run_prepared(&program, dispatch, &mut replay, &inputs, &captures)?,
			output
		)?;
		verify_eq!(replay.gates, expected.gates)?;
		verify_eq!(replay.prepared, ids)?;
	}
	let mut rejected = Backend::default();
	let positive = [ScalarValue::floating(FloatWidth::F64, 0.)?];
	let error = vm
		.run_prepared(&program, &prepared, &mut rejected, &inputs, &positive)
		.err()
		.or_fail()?;
	verify_true!(matches!(
		error.cause,
		RuntimeCause::InvalidVerifiedProgram(_)
	))?;
	let fresh = program.program().clone().verify(compile)?;
	let other_inputs = inputs.admit_linear::<Infallible>(&fresh)?;
	let error = vm
		.run_admitted(&program, &prepared, &mut rejected, &other_inputs, &captures)
		.err()
		.or_fail()?;
	verify_true!(matches!(
		error.cause,
		RuntimeCause::InvalidVerifiedProgram(_)
	))?;
	verify_true!(rejected.gates.is_empty())
}

#[gtest]
fn exact_storage_covers_deep_single_element_writes_and_one_short_rejects() -> Result<()> {
	const RANK: usize = 80;
	let mut b = Builder::new()?;
	let array = b.input_array::<Int<64>, RANK>("a", [1; RANK])?;
	let local = b.copy_array("local", &array)?;
	let zero = b.integer::<64>(0)?;
	let indices = std::array::from_fn(|_| zero.clone());
	b.ranked_write(&local, &indices, &b.integer(7)?)?;
	b.output("answer", &b.ranked_read(&local, &indices)?)?;
	let compile = CompileLimits::default();
	let program = b
		.finish(compile)?
		.into_ssa()?
		.into_linear(compile)?
		.verify(compile)?;
	let mut inputs = RunInputs::default();
	let mut value = ClassicalValue::Scalar(ScalarValue::signed(Width::new(64)?, 1)?);
	for _ in 0..RANK {
		value = ClassicalValue::Array(vec![value]);
	}
	inputs.insert("a", value)?;
	let storage_bytes = super::runtime_storage(&program, 1).or_fail()?;
	let limits = InterpreterLimits {
		storage_bytes,
		call_frames: 1,
		..InterpreterLimits::default()
	};
	let mut result = None;
	let statistics = allocation_counter::measure(|| {
		result =
			Some(Interpreter::new(limits).run(&program, &mut Backend::default(), &inputs, &[]));
	});
	let output = result.or_fail()??;
	verify_eq!(
		output
			.outputs
			.get("answer")
			.and_then(ClassicalValue::as_scalar)
			.or_fail()?
			.to_i128()?,
		7
	)?;
	verify_le!(usize::try_from(statistics.bytes_max)?, storage_bytes)?;
	let short = InterpreterLimits {
		storage_bytes: storage_bytes.checked_sub(1).or_fail()?,
		..limits
	};
	let error = Interpreter::new(short)
		.run(&program, &mut Backend::default(), &inputs, &[])
		.err()
		.or_fail()?;
	verify_true!(matches!(error.cause, RuntimeCause::StorageLimit))?;
	verify_true!(error.context.is_empty())
}

#[gtest]
fn singleton_dimensions_charge_every_level_and_do_not_use_a_stack_frame_each() -> Result<()> {
	let mut text = String::from("array[int");
	for _ in 0..8192 {
		text.push_str(",1");
	}
	text.push_str("] scratch;");
	let source = crate::SourceSnapshot::new(crate::SourceId::new(42), "singleton dimensions", text);
	let compile = CompileLimits::default();
	let program = crate::semantic::admit(crate::syntax::parse_source(&source)?, compile)?
		.into_ssa()?
		.into_linear(compile)?
		.verify(compile)?;
	let bytes = super::runtime_storage(&program, 1).or_fail()?;
	verify_ge!(bytes, 8192usize.saturating_mul(size_of::<ClassicalValue>()))?;
	let inputs = RunInputs::default();
	let mut backend = Backend::default();
	let limits = InterpreterLimits {
		storage_bytes: bytes,
		call_frames: 1,
		..InterpreterLimits::default()
	};
	let vm = Interpreter::new(limits);
	let output = vm.run(&program, &mut backend, &inputs, &[])?;
	let prepared = prepare_dispatch(&program, &[], InterpreterLimits::default())?;
	verify_eq!(
		vm.run_prepared(&program, &prepared, &mut backend, &inputs, &[])?,
		output
	)
}

#[gtest]
fn failed_specialization_releases_lanes_for_a_later_static_occurrence() -> Result<()> {
	let build = |power| -> Result<_> {
		let mut b = Builder::new()?;
		let target = [b.qubit("q", 1)?];
		b.gate_with_modifiers(
			GateKind::X,
			&[],
			&target,
			&[Modifier::Power(b.integer(power)?)],
		)?;
		b.gate(GateKind::H, &[], &target)?;
		let compile = CompileLimits::default();
		Ok(b.finish(compile)?
			.into_ssa()?
			.into_linear(compile)?
			.verify(compile)?)
	};
	let smaller = build(0)?;
	let allowance = prepare_dispatch(&smaller, &[], InterpreterLimits::default())?.retained_bytes();
	let program = build(2)?;
	let scratch = super::runtime_storage(&program, 1).or_fail()?;
	let limits = InterpreterLimits {
		storage_bytes: scratch.checked_add(allowance).or_fail()?,
		call_frames: 1,
		..InterpreterLimits::default()
	};
	let prepared = prepare_dispatch(&program, &[], limits)?;
	verify_le!(prepared.retained_bytes(), allowance)?;
	verify_eq!(
		prepared
			.gates()
			.map(|(_, request)| request.gate)
			.collect::<Vec<_>>(),
		vec![GateKind::H]
	)?;
	let mut replay = Backend::default();
	Interpreter::new(limits).run_prepared(
		&program,
		&prepared,
		&mut replay,
		&RunInputs::default(),
		&[],
	)?;
	verify_eq!(
		replay.gates.iter().map(|gate| gate.0).collect::<Vec<_>>(),
		vec![GateKind::X, GateKind::X, GateKind::H]
	)?;
	verify_eq!(replay.prepared.len(), 1)
}

#[gtest]
fn independent_checks_with_sparse_ids_report_their_own_consumers_without_spans() -> Result<()> {
	use crate::ssa::linear::{InstructionKind as K, LinearId};
	let mut b = Builder::new()?;
	let i = b.input::<Int<64>>("i")?;
	let j = b.input::<Int<64>>("j")?;
	let q = b.qubit("q", 2)?;
	let r = b.qubit("r", 2)?;
	b.gate(GateKind::X, &[], &[b.index(&q, &b.read(&i)?)?])?;
	b.gate(GateKind::H, &[], &[b.index(&r, &b.read(&j)?)?])?;
	let compile = CompileLimits::default();
	let original = b.finish(compile)?.into_ssa()?;
	let mut candidate = original.clone().into_linear(compile)?;
	let block = candidate.blocks.first_mut().or_fail()?;
	let sparse = LinearId::new(candidate.id, usize::MAX);
	let first = block
		.instructions
		.iter_mut()
		.find(|op| matches!(op.kind, K::Allocate { .. }))
		.or_fail()?
		.linear_results
		.first_mut()
		.or_fail()?;
	let id = std::mem::replace(&mut first.id, sparse);
	for item in &mut block.instructions {
		item.span = None;
		for operand in &mut item.linear_operands {
			if *operand == id {
				*operand = sparse;
			}
		}
	}
	// Keep both checked groups open by moving the first gate and its
	// restoration past the second check, retaining the two gate positions.
	let items = &mut block.instructions;
	let gate = items
		.iter()
		.position(|item| matches!(item.kind, K::Gate { .. }))
		.or_fail()?;
	let second = items
		.iter()
		.rposition(|item| matches!(item.kind, K::CheckedTake { .. }))
		.or_fail()?;
	items.get_mut(gate..=second).or_fail()?.rotate_left(2);
	let gates = items
		.iter()
		.enumerate()
		.filter_map(|(n, item)| matches!(item.kind, K::Gate { .. }).then_some(n))
		.collect::<Vec<_>>();
	let program = candidate.verify(compile)?;
	let limits = InterpreterLimits::default();
	let vm = Interpreter::new(limits);
	let prepared = prepare_dispatch(&program, &[], limits)?;
	for (left, right, bad) in [(2, 2, Some(0)), (0, 2, Some(1)), (-1, 0, None)] {
		let mut inputs = RunInputs::default();
		for (name, value) in [("i", left), ("j", right)] {
			inputs.insert(
				name,
				ClassicalValue::Scalar(ScalarValue::signed(Width::new(64)?, value)?),
			)?;
		}
		let mut reference_backend = Backend::default();
		let expected = reference::run(
			original.program(),
			&mut reference_backend,
			&inputs,
			&[],
			limits,
		);
		for dispatch in [None, Some(&prepared)] {
			let mut actual = Backend::default();
			let run = if let Some(dispatch) = dispatch {
				vm.run_prepared(&program, dispatch, &mut actual, &inputs, &[])
			} else {
				vm.run(&program, &mut actual, &inputs, &[])
			};
			if let Some(n) = bad {
				let error = run.err().or_fail()?;
				verify_true!(matches!(
					error.cause,
					RuntimeCause::Value(crate::classical::ValueError::Index {
						index: 2,
						length: 2
					})
				))?;
				verify_eq!(error.instruction, gates.get(n).copied())?;
				verify_eq!(error.span, None)?;
			} else {
				verify_eq!(&run?, expected.as_ref().or_fail()?)?;
				verify_eq!(actual.gates, reference_backend.gates)?;
			}
		}
	}
	Ok(())
}

#[gtest]
fn checked_payload_barriers_and_signed_adjoint_oracles_keep_physical_order() -> Result<()> {
	let mut b = Builder::new()?;
	let oracle = b.oracle("lookup", 1, 3)?;
	let i = b.input::<Int<64>>("i")?;
	let data = b.qubit("data", 3)?;
	let target = b.index(&data, &b.read(&i)?)?;
	let first = b.index(&data, &b.integer::<64>(0)?)?;
	let second = b.index(&data, &b.integer::<64>(1)?)?;
	b.payload(7, &[target.clone(), first.clone()])?;
	b.barrier(&[first.clone(), target.clone()])?;
	b.call_gate(
		&oracle,
		&[],
		&[second, first, target.clone()],
		&[
			Modifier::Control {
				positive: false,
				count: 1,
			},
			Modifier::Control {
				positive: true,
				count: 1,
			},
			Modifier::Adjoint,
			Modifier::Power(b.integer(2)?),
		],
	)?;
	b.barrier(&[])?;
	b.reset(&target)?;
	let compile = CompileLimits::default();
	let original = b.finish(compile)?.into_ssa()?;
	let program = original.clone().into_linear(compile)?.verify(compile)?;
	let defaults = InterpreterLimits::default();
	let prepared = prepare_dispatch(&program, &[], defaults)?;
	let mut inputs = RunInputs::default();
	inputs.insert(
		"i",
		ClassicalValue::Scalar(ScalarValue::signed(Width::new(64)?, -1)?),
	)?;
	let mut expected = Backend::default();
	let output = reference::run(original.program(), &mut expected, &inputs, &[], defaults)?;
	let controls = vec![
		QuantumControl {
			qubit: 1,
			positive: false,
		},
		QuantumControl {
			qubit: 0,
			positive: true,
		},
	];
	verify_eq!(
		expected.events,
		vec![
			Event::Payload(7, vec![2, 0]),
			Event::Barrier(vec![0, 2]),
			Event::Oracle(3, vec![2], controls.clone(), true),
			Event::Oracle(3, vec![2], controls, true),
			Event::Barrier(Vec::new()),
			Event::Reset(2),
		]
	)?;
	for steps in 0..=output.steps {
		let limits = InterpreterLimits { steps, ..defaults };
		let vm = Interpreter::new(limits);
		let mut old = Backend::default();
		let reference = reference::run(original.program(), &mut old, &inputs, &[], limits);
		let mut direct = Backend::default();
		let mut replay = Backend::default();
		let a = vm.run(&program, &mut direct, &inputs, &[]);
		let b = vm.run_prepared(&program, &prepared, &mut replay, &inputs, &[]);
		for (run, backend) in [(a, direct), (b, replay)] {
			verify_eq!(backend.events, old.events)?;
			if steps == output.steps {
				verify_eq!(run?, output)?;
			} else {
				let error = run.err().or_fail()?;
				let old = reference.as_ref().err().or_fail()?;
				verify_true!(matches!(error.cause, RuntimeCause::StepLimit))?;
				verify_eq!(error.completed_resets, old.completed_resets)?;
				verify_eq!(error.span, old.span)?;
				verify_eq!(error.context.len(), old.context.len())?;
			}
		}
	}
	Ok(())
}
