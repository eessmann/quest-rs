//! Checked entry admission, control flow, backend requests and run limits.
use crate::{
	SourceId, SourceSnapshot,
	classical::{ScalarValue, Width},
	semantic::{self, CompileLimits},
	ssa::{
		CoherentBody, LinearType, Routine, RoutineBody, RoutineKind, RoutineProgram, Type,
		VerifiedRoutineProgram,
	},
	syntax::parse_source,
	vm::{
		ClassicalValue, GateRequest, InterpreterLimits, QuantumBackend, RunInputs, RuntimeCause,
		direct,
	},
};
use googletest::prelude::*;
use std::io;

fn source(text: &str) -> Result<VerifiedRoutineProgram> {
	let source = SourceSnapshot::new(SourceId::new(1), "main", text);
	Ok(semantic::linked(
		&parse_source(&source)?,
		CompileLimits::default(),
	)?)
}

#[gtest]
fn only_control_flow_entries_are_runnable_even_without_formals() -> Result<()> {
	let limits = CompileLimits::default();
	let mut table = RoutineProgram::with_capacity(1, 0, 0, limits)?;
	let order = table
		.value_allocator(limits)?
		.allocate_linear(LinearType::Order)?;
	table.routines.push(Routine {
		id: table.entry,
		name: "empty".into(),
		parameters: vec![],
		result: Type::Void,
		kind: RoutineKind::Unitary,
		body: RoutineBody::Coherent(CoherentBody {
			linear_outputs: vec![order.id],
			linear_arguments: vec![order],
			..CoherentBody::default()
		}),
	});
	verify_true!(table.verify(limits)?.runnable().is_none())?;
	verify_true!(
		source("input int n; output int result = n;")?
			.runnable()
			.is_some()
	)
}

#[derive(Default)]
struct Observer {
	gates: usize,
	fail_gate: Option<usize>,
	measurements: usize,
	resets: usize,
}

impl QuantumBackend for Observer {
	type Error = io::Error;
	fn apply_gate(&mut self, _: GateRequest<'_>) -> io::Result<()> {
		self.gates = self.gates.saturating_add(1);
		if self.fail_gate == Some(self.gates) {
			return Err(io::Error::other("gate refused"));
		}
		Ok(())
	}
	fn measure(&mut self, _: usize) -> io::Result<bool> {
		self.measurements = self.measurements.saturating_add(1);
		Ok(false)
	}
	fn reset(&mut self, _: usize) -> io::Result<()> {
		self.resets = self.resets.saturating_add(1);
		Ok(())
	}
	fn barrier(&mut self, _: &[usize]) -> io::Result<()> {
		Err(io::Error::other("unexpected barrier"))
	}
}

fn int(value: i128) -> Result<ClassicalValue> {
	Ok(ClassicalValue::Scalar(ScalarValue::signed(
		Width::new(64)?,
		value,
	)?))
}

#[gtest]
fn one_snapshot_runs_on_new_inputs_and_checks_only_the_chosen_path() -> Result<()> {
	let program = source("input int n; output int result = 7; if (n > 0) { result = 15 / n; }")?;
	let run = program.runnable().or_fail()?;
	let mut backend = Observer::default();
	for (n, expected) in [(0, 7), (3, 5), (1, 15)] {
		let mut inputs = RunInputs::default();
		inputs.insert("n", int(n)?)?;
		let output = direct::run(run, &mut backend, &inputs, InterpreterLimits::default())?;
		verify_eq!(output.outputs.get("result"), Some(&int(expected)?))?;
	}
	let err = direct::run(
		run,
		&mut backend,
		&RunInputs::default(),
		InterpreterLimits::default(),
	)
	.err()
	.or_fail()?;
	verify_true!(matches!(err.cause, RuntimeCause::MissingInput(_)))?;
	verify_true!(err.span.is_some())
}

#[gtest]
fn repeated_procedures_write_through_references_and_return_the_last_result() -> Result<()> {
	use crate::ssa::{InstructionKind, RepeatCount, Repetition};
	let checked = source(
		"def bump(mutable array[int,2] row, int amount) -> int {
        row[0] += amount; return row[0];
    }
    def clear(mutable array[int,2] row) { row[0] = 0; }
    array[int,2] values = {1,9};
    output int last = bump(values,2);
    clear(values);
    output int after = values[0];",
	)?;
	let edit = |bump, clear| -> Result<_> {
		let mut program = checked.program().clone();
		let calls = program
			.blocks
			.iter_mut()
			.filter(|b| b.region == program.entry)
			.flat_map(|b| &mut b.instructions)
			.filter_map(|item| match &mut item.kind {
				InstructionKind::Call { modifiers, .. } => Some(modifiers),
				_ => None,
			});
		for (call, count) in calls.zip([bump, clear]) {
			call.repeat = Repetition::Fixed(RepeatCount::ONE.checked_mul(count)?);
		}
		Ok(program.verify_with_captures(checked.captures().clone(), CompileLimits::default()))
	};
	verify_true!(edit(0, 1)?.is_err())?;
	for (bump, clear, last, after) in [(1, 1, 3, 0), (3, 0, 7, 7), (4, 2, 9, 0)] {
		let program = edit(bump, clear)??;
		let output = direct::run(
			program.runnable().or_fail()?,
			&mut Observer::default(),
			&RunInputs::default(),
			InterpreterLimits::default(),
		)?;
		verify_eq!(output.outputs.get("last"), Some(&int(last)?))?;
		verify_eq!(output.outputs.get("after"), Some(&int(after)?))?;
	}
	Ok(())
}

#[derive(Default)]
struct Effects<const HAS_MATRIX: bool, const HAS_CHANNEL: bool> {
	seen: Vec<&'static str>,
}

impl<const M: bool, const C: bool> QuantumBackend for Effects<M, C> {
	type Error = io::Error;
	const MATRIX: Option<crate::vm::MatrixHandler<Self>> = if M {
		Some(|backend, request| {
			use crate::vm::QuantumControl;
			if request.capture != 7
				|| request.matrix.dimension() != 2
				|| request.adjoint
				|| request.targets != [1]
				|| request.controls
					!= [
						QuantumControl {
							qubit: 2,
							positive: false,
						},
						QuantumControl {
							qubit: 0,
							positive: true,
						},
					] {
				return Err(io::Error::other("wrong matrix"));
			}
			backend.seen.push("matrix");
			Ok(())
		})
	} else {
		None
	};
	const CHANNEL: Option<crate::vm::ChannelHandler<Self>> = if C {
		Some(|backend, request| {
			if request.capture != 4
				|| request.targets != [2, 0]
				|| request.channel.tolerance().to_bits() != (-0.0f64).to_bits()
			{
				return Err(io::Error::other("wrong channel"));
			}
			backend.seen.push("channel");
			Ok(())
		})
	} else {
		None
	};
	fn apply_gate(&mut self, _: GateRequest<'_>) -> io::Result<()> {
		self.seen.push("gate");
		Ok(())
	}
	fn measure(&mut self, _: usize) -> io::Result<bool> {
		Err(io::Error::other("unexpected measurement"))
	}
	fn reset(&mut self, _: usize) -> io::Result<()> {
		Err(io::Error::other("unexpected reset"))
	}
	fn barrier(&mut self, wires: &[usize]) -> io::Result<()> {
		self.seen.push(match wires {
			[] => "all",
			[1, 0] => "pair",
			_ => return Err(io::Error::other("wrong barrier")),
		});
		Ok(())
	}
}

#[gtest]
fn both_checked_handlers_are_admitted_before_any_effect_and_receive_ordered_wires() -> Result<()> {
	use crate::{
		GateKind, KrausChannel, MatrixPolicy, NumericalOperator, QuantumPayload,
		ssa::{Captures, InstructionKind},
	};
	let initial = source(
		"qubit[3] q; h q[0]; barrier; ccx q[2],q[0],q[1]; barrier q[1],q[0]; cx q[2],q[0];",
	)?;
	let mut table = initial.program().clone();
	for item in table.blocks.iter_mut().flat_map(|b| &mut b.instructions) {
		match item.kind {
			InstructionKind::Gate {
				gate: GateKind::Ccx,
				..
			} => item.kind = InstructionKind::Payload { capture: 7 },
			InstructionKind::Gate {
				gate: GateKind::Cx, ..
			} => item.kind = InstructionKind::Payload { capture: 4 },
			_ => {}
		}
	}
	let policy = MatrixPolicy::default();
	let identity = |n| NumericalOperator::from_fn(n, policy, |r, c| f64::from(r == c).into());
	let bank = Captures {
		quantum: std::sync::Arc::new(
			[
				(
					7,
					QuantumPayload::Matrix {
						matrix: identity(2)?,
						control_states: vec![false, true].into(),
					},
				),
				(
					4,
					QuantumPayload::Channel(KrausChannel::new(vec![identity(4)?], -0.0, policy)?),
				),
			]
			.into(),
		),
		..Captures::default()
	};
	let linked = table.verify_with_captures(bank, CompileLimits::default())?;
	let runnable = linked.runnable().or_fail()?;
	let limits = InterpreterLimits::default();
	let inputs = RunInputs::default();
	let mut matrix = Effects::<true, false>::default();
	let mut channel = Effects::<false, true>::default();
	let mut full = Effects::<true, true>::default();
	let dispatch = direct::prepared::prepare_dispatch(runnable, limits)?;
	let error = dispatch
		.close(limits, usize::MAX, Observer::MATRIX, |_| {})
		.err()
		.or_fail()?;
	verify_true!(matches!(error.cause, RuntimeCause::Unsupported("channel")))?;
	for (err, expected) in [
		(
			direct::run(runnable, &mut matrix, &inputs, limits)
				.err()
				.or_fail()?,
			"channel",
		),
		(
			direct::run(runnable, &mut channel, &inputs, limits)
				.err()
				.or_fail()?,
			"matrix",
		),
		(
			direct::run_prepared(runnable, &dispatch, &mut matrix, &inputs, limits)
				.err()
				.or_fail()?,
			"channel",
		),
		(
			direct::run_prepared(runnable, &dispatch, &mut channel, &inputs, limits)
				.err()
				.or_fail()?,
			"matrix",
		),
	] {
		verify_true!(matches!(err.cause, RuntimeCause::Unsupported(name) if name==expected))?;
	}
	verify_true!(matrix.seen.is_empty() && channel.seen.is_empty())?;
	direct::run(runnable, &mut full, &inputs, limits)?;
	verify_eq!(full.seen, ["gate", "all", "matrix", "pair", "channel"])?;
	verify_eq!(
		dispatch
			.matrices()
			.map(|(key, op, signs)| (key, op.dimension(), signs))
			.collect::<Vec<_>>(),
		[(7, 2, [false, true].as_slice())]
	)?;
	verify_eq!(
		dispatch
			.channels()
			.map(|(key, channel)| (key, channel.tolerance().to_bits()))
			.collect::<Vec<_>>(),
		[(4, (-0.0f64).to_bits())]
	)?;
	verify_false!(dispatch.requires_reset())?;
	let mut prepared = Effects::<true, true>::default();
	direct::run_prepared(runnable, &dispatch, &mut prepared, &inputs, limits)?;
	verify_eq!(prepared.seen, full.seen)
}

#[gtest]
fn a_million_source_calls_keep_the_same_peak_and_total_memory_as_one() -> Result<()> {
	let measure = |count: usize| -> Result<_> {
		let verified = source(&format!(
			"gate flip a {{ x a; }} qubit q; pow({count}) @ flip q;"
		))?;
		let runnable = verified.runnable().or_fail()?;
		let mut backend = Observer::default();
		let inputs = RunInputs::default();
		let limits = InterpreterLimits {
			call_frames: 2,
			steps: count.checked_add(11).or_fail()?,
			storage_bytes: 4096,
		};
		let bytes = direct::runtime_storage(runnable, limits.call_frames).or_fail()?;
		verify_le!(bytes, limits.storage_bytes)?;
		let limits = InterpreterLimits {
			storage_bytes: bytes,
			..limits
		};
		for (short, expected) in [
			(
				InterpreterLimits {
					call_frames: 1,
					..limits
				},
				"frame",
			),
			(
				InterpreterLimits {
					storage_bytes: bytes.checked_sub(1).or_fail()?,
					..limits
				},
				"storage",
			),
			(
				InterpreterLimits {
					steps: limits.steps.checked_sub(2).or_fail()?,
					..limits
				},
				"steps",
			),
		] {
			let err = direct::run(runnable, &mut backend, &inputs, short)
				.err()
				.or_fail()?;
			verify_true!(matches!(
				(expected, err.cause),
				("frame", RuntimeCause::FrameLimit)
					| ("storage", RuntimeCause::StorageLimit)
					| ("steps", RuntimeCause::StepLimit)
			))?;
			verify_eq!(backend.gates, 0)?;
		}
		let mut result = None;
		let allocations = allocation_counter::measure(|| {
			result = Some(direct::run(runnable, &mut backend, &inputs, limits));
		});
		verify_eq!(result.or_fail()??.steps, limits.steps)?;
		verify_eq!(backend.gates, count)?;
		verify_le!(usize::try_from(allocations.bytes_max)?, bytes)?;
		Ok((bytes, allocations.bytes_max, allocations.bytes_total))
	};
	verify_eq!(measure(1)?, measure(1_000_000)?)
}

#[gtest]
fn interleaved_selections_keep_their_powers_and_report_the_right_consumer_after_an_edit()
-> Result<()> {
	use super::super::{C, Vector};
	use crate::ssa::{InstructionKind as K, LinearId};
	let original = source(
		"input int i; input int j; input int n; input int m;
        qubit[2] a; qubit[2] b; pow(n) @ x a[i]; pow(m) @ x b[j];",
	)?;
	let mut table = original.program().clone();
	let items = &mut table.blocks.first_mut().or_fail()?.instructions;
	// Hold both selections at once. The two powers must stay associated
	// with the right consumer, including for sparse IDs and absent spans.
	let first = items
		.iter()
		.position(|item| matches!(item.kind, K::Gate { .. }))
		.or_fail()?;
	let last = items
		.iter()
		.rposition(|item| matches!(item.kind, K::CheckedTake { .. }))
		.or_fail()?;
	items.get_mut(first..=last).or_fail()?.rotate_left(2);
	let allocation = items
		.iter_mut()
		.find(|item| matches!(item.kind, K::Allocate { .. }))
		.or_fail()?;
	let wire = allocation.linear_results.first_mut().or_fail()?;
	let sparse = LinearId::new(table.id, usize::MAX);
	let old = std::mem::replace(&mut wire.id, sparse);
	for item in &mut *items {
		item.span = None;
		for id in &mut item.linear_operands {
			if *id == old {
				*id = sparse;
			}
		}
	}
	let sites = items
		.iter()
		.enumerate()
		.filter_map(|(i, item)| matches!(item.kind, K::Gate { .. }).then_some(i))
		.collect::<Vec<_>>();
	let checked =
		table.verify_with_captures(original.captures().clone(), CompileLimits::default())?;
	for (i, j, failed) in [(-1, 0, None), (2, 2, Some(0)), (0, 2, Some(1))] {
		let mut inputs = RunInputs::default();
		for (name, value) in [("i", i), ("j", j), ("n", 1), ("m", 2)] {
			inputs.insert(name, int(value)?)?;
		}
		let mut backend = Vector::new(4, 0, 0);
		let result = direct::run(
			checked.runnable().or_fail()?,
			&mut backend,
			&inputs,
			InterpreterLimits::default(),
		);
		if let Some(index) = failed {
			let error = result.err().or_fail()?;
			verify_true!(matches!(
				error.cause,
				RuntimeCause::Value(crate::classical::ValueError::Index {
					index: 2,
					length: 2
				})
			))?;
			verify_eq!(error.instruction, sites.get(index).copied())?;
			verify_true!(error.span.is_none())?;
		} else {
			result?;
			backend.check(&[(2, C::ONE)])?;
		}
	}
	Ok(())
}

#[gtest]
fn mixed_procedure_bounds_precede_alias_and_a_refused_gate_keeps_progress() -> Result<()> {
	let text = "gate pair a { x a; h a; }
    def sample(qubit a, mutable array[int,2] row, qubit b) {
        bit result = measure a;
        reset b;
        row[1] += 1;
        pair a;
    }
    input int i; input int j; input int k;
    qubit[2] q;
    array[int,2,2] data = {{1,2},{3,4}};
    sample(q[i],data[j],q[k]);";
	let checked = source(text)?;
	let runnable = checked.runnable().or_fail()?;
	for (i, j, k, expected) in [
		(2, 3, 4, Some(2)),
		(0, 3, 0, Some(3)),
		(0, 0, 4, Some(4)),
		(1, 1, 1, None),
		(0, 1, 1, None),
	] {
		let mut inputs = RunInputs::default();
		for (name, value) in [("i", i), ("j", j), ("k", k)] {
			inputs.insert(name, int(value)?)?;
		}
		let mut backend = Observer {
			fail_gate: Some(2),
			..Observer::default()
		};
		let err = direct::run(
			runnable,
			&mut backend,
			&inputs,
			InterpreterLimits::default(),
		)
		.err()
		.or_fail()?;
		let reached = i == 0 && j == 1 && k == 1;
		if let Some(index) = expected {
			verify_true!(
				matches!(err.cause,RuntimeCause::Value(crate::classical::ValueError::Index{index:n,length:2}) if n==index)
			)?;
		} else if reached {
			verify_true!(
				matches!(&err.cause,RuntimeCause::Backend(cause) if cause.to_string()=="gate refused")
			)?;
		} else {
			verify_true!(matches!(err.cause, RuntimeCause::Alias))?;
		}
		let count = usize::from(reached);
		verify_eq!(err.context.len(), 1usize.saturating_add(count))?;
		verify_eq!(
			err.span.or_fail()?.range().start,
			text.find(if reached { "pair a;" } else { "sample(q[" })
				.or_fail()?
		)?;
		verify_eq!(err.completed_measurements, count)?;
		verify_eq!(err.completed_resets, count)?;
		verify_eq!(backend.measurements, count)?;
		verify_eq!(backend.resets, count)?;
		verify_eq!(backend.gates, count.saturating_mul(2))?;
	}
	Ok(())
}

mod workspace;

mod closed;
mod output;
