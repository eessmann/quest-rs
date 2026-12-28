//! Source diagnostics, nested calls and phases through the complete stream.
use super::{C, Dense, Mat, restore};
use crate::{
	GateKind,
	semantic::{self, CompileLimits},
	ssa::{
		RoutineBody, VerifiedRoutineProgram,
		gate_edits::{Gate, GateEdit},
		storage::Writer,
	},
	vm::{
		GateRequest, InterpreterLimits, QuantumBackend, RunInputs, RuntimeCause,
		direct::{self, prepared::prepare_dispatch},
	},
};
use googletest::prelude::*;
use std::{collections::BTreeMap, io};

fn linked(text: &str) -> Result<VerifiedRoutineProgram> {
	let input = super::super::super::import("stored", text)?.into_typed();
	Ok(semantic::linked(input.syntax(), CompileLimits::default())?)
}
fn replace(
	owner: &VerifiedRoutineProgram,
	name: &str,
	position: usize,
	word: &[GateKind],
) -> Result<VerifiedRoutineProgram> {
	let entry = owner
		.program()
		.routines
		.iter()
		.find(|r| r.name == name)
		.or_fail()?;
	let block = match &entry.body {
		RoutineBody::Coherent(body) => body.bindings,
		RoutineBody::ControlFlow { .. } => None,
	}
	.or_fail()?;
	let block = owner.block_handle(block).or_fail()?;
	let view = owner
		.static_gates(block, &mut CompileLimits::default())?
		.or_fail()?;
	let original = view.get(position).and_then(Option::as_ref).or_fail()?;
	let gates = word
		.iter()
		.map(|&kind| Gate {
			kind,
			origin: position,
			wires: original.wires().collect(),
			controls: vec![],
			arguments: vec![],
			adjoint: false,
		})
		.collect();
	Ok(owner
		.edit_gates(
			&[GateEdit {
				block,
				positions: vec![position],
				interface: None,
				gates,
			}],
			CompileLimits::default(),
		)?
		.program)
}

#[derive(Default)]
struct Phases(usize);
impl QuantumBackend for Phases {
	type Error = io::Error;
	fn apply_gate(&mut self, request: GateRequest<'_>) -> io::Result<()> {
		if request.gate != GateKind::S
			|| request.targets != [0]
			|| request.inverse
			|| !request.controls.is_empty()
		{
			return Err(io::Error::other("unexpected emission"));
		}
		self.0 = self.0.saturating_add(1);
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
fn edited_emissions_replay_a_million_times_without_growing_storage() -> Result<()> {
	let mut lengths = None;
	for n in [0usize, 1, 1_000_000] {
		let source = linked(&format!(
			"gate turn a {{ z a; }} qubit q; pow({n}) @ turn q;"
		))?;
		let edited = replace(&source, "turn", 0, &[GateKind::S, GateKind::S])?;
		let mut stream = Writer::buffer(CompileLimits::default(), edited.retained_bytes())?;
		stream.program(&edited)?;
		let len = stream.finish().len();
		verify_eq!(*lengths.get_or_insert(len), len)?;
		let owner = restore(&edited)?;
		let entry = owner.runnable().or_fail()?;
		let emissions = n.saturating_mul(2);
		// Five CFG steps through the call, three for entry/block/return,
		// two source checks, one CFG return. Each emitted S costs one step.
		let limits = InterpreterLimits {
			storage_bytes: 32 * 1024,
			steps: 11usize.saturating_add(emissions),
			..InterpreterLimits::default()
		};
		let prepared = prepare_dispatch(entry, limits)?;
		verify_eq!(prepared.gates().count(), if n == 0 { 0 } else { 2 })?;
		let inputs = RunInputs::default();
		for replay in [false, true] {
			let mut backend = Phases::default();
			let result = if replay {
				direct::run_prepared(entry, &prepared, &mut backend, &inputs, limits)?
			} else {
				direct::run(entry, &mut backend, &inputs, limits)?
			};
			verify_eq!(result.steps, limits.steps)?;
			verify_eq!(backend.0, emissions)?;
		}
	}
	Ok(())
}

#[gtest]
fn procedure_results_and_mutable_arrays_survive_control_flow() -> Result<()> {
	use super::super::super::runner::{Expected, exercise_source};
	let source = "def add(mutable array[int,2] row, int n) -> int {
        row[0] += n; return row[0];
    }
    array[int,2] values = {1,9};
    for int i in [0:2] { if (i != 1) { values[0] += i; } }
    output int result = add(values,2);
    output int after = values[0];";
	let module = super::super::super::import("stored", source)?.into_typed();
	let owner = restore(&semantic::linked(
		module.syntax(),
		CompileLimits::default(),
	)?)?;
	exercise_source(
		&crate::vm::reference::comparison(module)?,
		owner.runnable().or_fail()?,
		&RunInputs::default(),
		&Expected::Complete,
	)
}

#[gtest]
fn a_source_barrier_still_fails_at_the_original_dispatch_step() -> Result<()> {
	let text = "gate fenced a { barrier a; } qubit q; fenced q;";
	let owner = restore(&linked(text)?)?;
	let entry = owner.runnable().or_fail()?;
	let dispatch = prepare_dispatch(entry, InterpreterLimits::default())?;
	let inputs = RunInputs::default();
	for steps in [7, 8] {
		let limits = InterpreterLimits {
			steps,
			..InterpreterLimits::default()
		};
		for replay in [false, true] {
			let mut backend = Phases::default();
			let error = if replay {
				direct::run_prepared(entry, &dispatch, &mut backend, &inputs, limits)
			} else {
				direct::run(entry, &mut backend, &inputs, limits)
			}
			.err()
			.or_fail()?;
			verify_eq!(backend.0, 0)?;
			verify_true!(matches!(
				(steps, error.cause),
				(7, RuntimeCause::StepLimit)
					| (
						8,
						RuntimeCause::InvalidVerifiedProgram("barrier inside unitary gate")
					)
			))?;
			if steps == 8 {
				verify_eq!(
					error.span.or_fail()?.range().start,
					text.find("barrier").or_fail()?
				)?;
			}
		}
	}
	Ok(())
}

#[gtest]
fn a_conjugation_selected_with_its_adjoint_preserves_relative_phase() -> Result<()> {
	use crate::{
		Angle, Routine, Unitary,
		quantum::{ControlState, Gate as Primitive, QuantumRegionBuilder},
		routine::link::{Import, link},
		ssa::{CallArgument, CallModifiers, InstructionKind},
	};
	let limits = CompileLimits::default();
	let mut outside = QuantumRegionBuilder::new(1, 0)?;
	outside.gate(Primitive::X, &[outside.qubit(0)?], &[])?;
	let outside = Routine::<Unitary>::from_region(&outside.finish()?, limits)?;
	let mut middle = QuantumRegionBuilder::new(1, 0)?;
	middle.gate(Primitive::S, &[middle.qubit(0)?], &[])?;
	middle.barrier(&[middle.qubit(0)?])?;
	middle.global_phase(Angle::radians(0.375)?, &[])?;
	let middle = Routine::<Unitary>::from_region(&middle.finish()?, limits)?;
	let arm = middle.conjugated_by(&outside, limits)?;
	let choice = arm
		.select(&arm.adjoint().repeat(2)?, limits)?
		.controlled(&[ControlState::Zero], limits)?;
	let base = linked("qubit[3] q; barrier q[2],q[0],q[1];")?;
	let mut table = base.program().clone();
	let id = table.routine_id(table.routines.len());
	let item = table
		.blocks
		.iter_mut()
		.flat_map(|b| &mut b.instructions)
		.find(|i| matches!(i.kind, InstructionKind::Barrier { .. }))
		.or_fail()?;
	item.kind = InstructionKind::Call {
		region: id,
		arguments: vec![CallArgument::Quantum; 3],
		modifiers: CallModifiers::default(),
		memory: None,
	};
	let source = link(&table, base.captures(), &[Import::new(id, &choice)], limits)?;
	let owner = restore(source.verified())?;
	let oracles = BTreeMap::new();
	let payloads = BTreeMap::new();
	for j in 0..8 {
		// X S X = diag(i,1). The active arm on selector 1 applies
		// its adjoint twice. Bit 1 bypasses both arms, phase included.
		let u = C::cis(0.375) * if j < 4 { C::I } else { C::ONE };
		let phase = if j & 2 != 0 {
			C::ONE
		} else if j & 1 == 0 {
			u
		} else {
			(u * u).conj()
		};
		let expected = Mat::from_fn(8, 1, |i, _| if i == j { phase } else { C::ZERO });
		let start = Dense::<false>::from_banks(3, &oracles, &payloads, &[(j, C::ONE)], 0);
		super::compare(source.verified(), &owner, start, &[], &expected)?;
	}
	Ok(())
}

#[gtest]
fn checked_takes_dynamic_powers_and_seeded_feedback_match_the_source_interpreter() -> Result<()> {
	use super::super::super::runner::{Expected, exercise_source};
	use crate::{
		classical::{FloatWidth, ScalarValue, Width},
		vm::{ClassicalValue, reference},
	};
	for (text, nested) in [
		(include_str!("../../runner/nested_call.qasm"), true),
		(include_str!("../../runner/counted.qasm"), false),
	] {
		let module = super::super::super::import("stored", text)?.into_typed();
		let owner = restore(&semantic::linked(
			module.syntax(),
			CompileLimits::default(),
		)?)?;
		let source = reference::comparison(module)?;
		for count in [-1, 0, 2] {
			let mut inputs = RunInputs::default();
			let int = |n| ScalarValue::signed(Width::new(64)?, n).map(ClassicalValue::Scalar);
			inputs.insert("count", int(count)?)?;
			if nested {
				inputs.insert(
					"theta",
					ClassicalValue::Scalar(ScalarValue::floating(FloatWidth::F64, 1.0)?),
				)?;
			} else {
				inputs.insert("i", int(0)?)?;
				inputs.insert("j", int(1)?)?;
			}
			// This comparison also checks the next draw, exact outputs
			// and measurement/reset progress from seeds 0 and 3.
			exercise_source(
				&source,
				owner.runnable().or_fail()?,
				&inputs,
				&Expected::Complete,
			)?;
		}
	}
	Ok(())
}

#[gtest]
fn shared_and_independent_leaf_calls_bind_each_angle_under_control() -> Result<()> {
	use proptest::{
		prelude::*,
		test_runner::{Config, RngAlgorithm, TestRng, TestRunner},
	};
	let mut runner = TestRunner::new_with_rng(
		Config {
			cases: 36,
			failure_persistence: None,
			..Config::default()
		},
		TestRng::deterministic_rng(RngAlgorithm::ChaCha),
	);
	let cases = (any::<i8>(), any::<bool>(), any::<bool>(), 1u8..=3);
	runner.run(&cases, |(n, shared, positive, count)| {
		columns(f64::from(n) / 16., shared, positive, count)
			.map_err(|e| TestCaseError::fail(e.to_string()))
	})?;
	Ok(())
}

fn columns(theta: f64, shared: bool, positive: bool, count: u8) -> Result<()> {
	use crate::{
		classical::{FloatWidth, ScalarValue},
		vm::ClassicalValue,
	};
	let second = if shared { "first" } else { "other" };
	let control = if positive { "ctrl" } else { "negctrl" };
	let source = linked(&format!(
		"gate first(t) a {{ rz(t) a; gphase(t); }}
        gate other(t) a {{ rz(t) a; gphase(t); }}
        gate pair(t) a {{ first(t) a; inv @ {second}(0.25) a; }}
        input float[64] theta; qubit[2] q;
        pow({count}) @ {control} @ pair(theta) q[0],q[1];"
	))?;
	let owner = restore(&source)?;
	let vm = InterpreterLimits::default();
	let entry = owner.runnable().or_fail()?;
	let dispatch = prepare_dispatch(entry, vm)?;
	verify_eq!(dispatch.gates().count(), if shared { 2 } else { 4 })?;
	let oracles = BTreeMap::new();
	let payloads = BTreeMap::new();
	for actual in [theta, theta + 0.125] {
		let mut inputs = RunInputs::default();
		inputs.insert(
			"theta",
			ClassicalValue::Scalar(ScalarValue::floating(FloatWidth::F64, actual)?),
		)?;
		for j in 0..4 {
			// e^(it) Rz(t) gives phases t/2 and 3t/2. Dense compares
			// every entry within 2e-12 for at most 12 phase factors.
			let phase = if (j & 1 != 0) == positive {
				let angle = (actual - 0.25) * f64::from(count);
				C::cis(if j < 2 { angle * 0.5 } else { angle * 1.5 })
			} else {
				C::ONE
			};
			let expected = Mat::from_fn(4, 1, |i, _| if i == j { phase } else { C::ZERO });
			let mut a = Dense::<false>::from_banks(2, &oracles, &payloads, &[(j, C::ONE)], 0);
			let mut b = a.clone();
			let output = direct::run(entry, &mut a, &inputs, vm)?;
			verify_eq!(
				direct::run_prepared(entry, &dispatch, &mut b, &inputs, vm)?,
				output
			)?;
			a.check(&expected)?;
			b.check(&expected)?;
		}
	}
	Ok(())
}

#[gtest]
fn deleted_arithmetic_still_fails_on_the_last_binding_before_effects() -> Result<()> {
	// The 1024th leaf fails before any effect. The retained source
	// checkpoints and a single surviving gate require 28,657 steps.
	let text = include_str!("../../runner/shared.qasm");
	let original = linked(text)?;
	let edited = replace(&original, "leaf", 1, &[])?;
	let loaded = restore(&edited)?;
	let inputs = RunInputs::default();
	let vm = InterpreterLimits::default();
	let expected = direct::run(
		original.runnable().or_fail()?,
		&mut Phases::default(),
		&inputs,
		vm,
	)
	.err()
	.or_fail()?;
	let entry = loaded.runnable().or_fail()?;
	let dispatch = prepare_dispatch(entry, vm)?;
	verify_eq!(dispatch.gates().count(), 1)?;
	for steps in [28_656, 28_657] {
		let limits = InterpreterLimits { steps, ..vm };
		for replay in [false, true] {
			let mut trace = Phases::default();
			let error = if replay {
				direct::run_prepared(entry, &dispatch, &mut trace, &inputs, limits)
			} else {
				direct::run(entry, &mut trace, &inputs, limits)
			}
			.err()
			.or_fail()?;
			verify_eq!(trace.0, 0)?;
			verify_eq!(error.span, expected.span)?;
			verify_eq!(error.context.len(), expected.context.len())?;
			for (new, old) in error.context.iter().zip(&expected.context) {
				verify_eq!(new.region.owner(), loaded.program().id)?;
				verify_eq!(new.block.owner(), loaded.program().id)?;
				verify_eq!(new.region.index(), old.region.index())?;
				verify_eq!(new.block.index(), old.block.index())?;
			}
			verify_eq!(error.instruction, expected.instruction)?;
			verify_true!(matches!(
				(steps, error.cause),
				(28_656, RuntimeCause::StepLimit)
					| (
						28_657,
						RuntimeCause::Value(crate::classical::ValueError::DivisionByZero)
					)
			))?;
		}
	}
	Ok(())
}
