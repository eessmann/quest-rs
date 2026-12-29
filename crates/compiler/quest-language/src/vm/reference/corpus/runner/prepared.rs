//! Observe publication and replay only through the checked entry and backend requests.
use crate::{
	GateKind, SourceId, SourceSnapshot,
	semantic::{self, CompileLimits},
	ssa::VerifiedRoutineProgram,
	syntax::parse_source,
	vm::{
		DispatchId, GateRequest, InterpreterLimits, QuantumBackend, QuantumControl, RunInputs,
		direct::{
			self,
			prepared::{PreparedGate, prepare_dispatch},
		},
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

#[derive(Debug, PartialEq, Eq)]
struct Gate {
	kind: GateKind,
	parameters: Vec<u64>,
	targets: Vec<usize>,
	controls: Vec<QuantumControl>,
	inverse: bool,
}

fn addresses(request: GateRequest<'_>) -> [usize; 3] {
	[
		request.parameters.as_ptr().addr(),
		request.targets.as_ptr().addr(),
		request.controls.as_ptr().addr(),
	]
}

#[derive(Default)]
struct Trace {
	gates: Vec<Gate>,
	prepared: Vec<(DispatchId, [usize; 3])>,
	matrices: Vec<matrices::Matrix>,
}

impl QuantumBackend for Trace {
	type Error = io::Error;
	const MATRIX: Option<crate::vm::MatrixHandler<Self>> = Some(|backend, request| {
		backend.matrices.push(matrices::Matrix {
			capture: request.capture,
			evidence: request.matrix.evidence_identity(),
			targets: request.targets.to_vec(),
			controls: request.controls.to_vec(),
			adjoint: request.adjoint,
		});
		Ok(())
	});

	fn apply_prepared_gate(&mut self, id: DispatchId, request: GateRequest<'_>) -> io::Result<()> {
		self.prepared.push((id, addresses(request)));
		self.apply_gate(request)
	}

	fn apply_gate(&mut self, request: GateRequest<'_>) -> io::Result<()> {
		self.gates.push(Gate {
			kind: request.gate,
			parameters: request.parameters.iter().map(|p| p.to_bits()).collect(),
			targets: request.targets.to_vec(),
			controls: request.controls.to_vec(),
			inverse: request.inverse,
		});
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
fn two_fixed_lanes_supply_four_requests_with_the_same_operands() -> Result<()> {
	let program = source("qubit[2] c; qubit[2] q; pow(2) @ negctrl @ rx(0.5) c, q;")?;
	let runnable = program.runnable().or_fail()?;
	let limits = InterpreterLimits::default();
	let inputs = RunInputs::default();
	let dispatch = prepare_dispatch(runnable, limits)?;
	let mut lanes = Vec::new();
	for (id, gate) in dispatch.gates() {
		let PreparedGate::Fixed(request) = gate else {
			return fail!("a static rotation must retain its operands");
		};
		lanes.push((id, addresses(request)));
	}
	verify_eq!(lanes.len(), 2)?;
	verify_lt!(lanes.first().or_fail()?.0, lanes.last().or_fail()?.0)?;
	let mut plain = Trace::default();
	let expected = direct::run(runnable, &mut plain, &inputs, limits)?;
	let mut replay = Trace::default();
	let actual = direct::run_prepared(runnable, &dispatch, &mut replay, &inputs, limits)?;
	verify_eq!(actual, expected)?;
	verify_eq!(replay.gates, plain.gates)?;
	verify_eq!(replay.prepared, lanes.repeat(2))?;
	let mut closed = dispatch.close(limits, usize::MAX, Trace::MATRIX, |_| {})?;
	verify_eq!(closed.output(), &expected)?;
	verify_eq!(closed.fixed_gates().count(), 2)?;
	let mut actual = Trace::default();
	closed.replay(&mut actual)?;
	verify_eq!(actual.prepared, lanes.repeat(2))?;
	verify_eq!(actual.gates, plain.gates)?;
	for steps in 0..expected.steps {
		let mut backend = Trace::default();
		let cut = InterpreterLimits { steps, ..limits };
		let error = direct::run_prepared(runnable, &dispatch, &mut backend, &inputs, cut)
			.err()
			.or_fail()?;
		verify_true!(matches!(error.cause, crate::vm::RuntimeCause::StepLimit))?;
		// Only the last possible cutoff has admitted all four requests.
		let completed = if steps.saturating_add(1) == expected.steps {
			4
		} else {
			0
		};
		verify_eq!(backend.gates.len(), completed)?;
	}
	for (gate, (control, target)) in replay.gates.iter().zip([(0, 2), (1, 3), (0, 2), (1, 3)]) {
		verify_eq!(gate.targets, [target])?;
		verify_eq!(
			gate.controls,
			[QuantumControl {
				qubit: control,
				positive: false
			}]
		)?;
		verify_eq!(gate.parameters, [0.5f64.to_bits()])?;
	}
	Ok(())
}

#[gtest]
fn stale_dispatch_cannot_replay_after_rebinding_even_between_signed_zeros() -> Result<()> {
	use crate::{
		classical::{FloatWidth, ScalarValue},
		ssa::{Captures, InstructionKind as K, LinearType, Order},
		vm::RuntimeCause,
	};
	let mut template = source("qubit q; rx(0.5) q;")?.program().clone();
	let output = template
		.value_allocator(CompileLimits::default())?
		.allocate_linear(LinearType::Order)?
		.id;
	let block = template.blocks.first_mut().or_fail()?;
	let input = std::mem::replace(block.linear_outputs.last_mut().or_fail()?, output);
	let argument = block
		.instructions
		.iter_mut()
		.find(|i| matches!(i.kind, K::Constant(_)))
		.or_fail()?;
	argument.order = Some(Order { input, output });
	argument.kind = K::Capture {
		index: 0,
		ty: argument.results.first().or_fail()?.ty.clone(),
	};
	let bind = |angle| -> Result<_> {
		let bank = Captures {
			scalars: [ScalarValue::floating(FloatWidth::F64, angle)?].into(),
			..Captures::default()
		};
		Ok(template
			.clone()
			.verify_with_captures(bank, CompileLimits::default())?)
	};
	let first = bind(-0.0)?;
	let limits = InterpreterLimits::default();
	let dispatch = prepare_dispatch(first.runnable().or_fail()?, limits)?;
	verify_true!(template.clone().verify(CompileLimits::default()).is_err())?;
	let second = bind(0.0)?;
	let inputs = RunInputs::default();
	let mut trace = Trace::default();
	for stale in [&second, &bind(-0.0)?] {
		let error = direct::run_prepared(
			stale.runnable().or_fail()?,
			&dispatch,
			&mut trace,
			&inputs,
			limits,
		)
		.err()
		.or_fail()?;
		verify_true!(matches!(
			error.cause,
			RuntimeCause::InvalidVerifiedProgram(_)
		))?;
		verify_true!(trace.gates.is_empty())?;
	}
	let next = prepare_dispatch(second.runnable().or_fail()?, limits)?;
	verify_ne!(
		dispatch.gates().next().or_fail()?.0,
		next.gates().next().or_fail()?.0
	)?;
	for (owner, publication, angle) in [(&first, &dispatch, -0.0f64), (&second, &next, 0.0)] {
		let mut trace = Trace::default();
		direct::run_prepared(
			owner.runnable().or_fail()?,
			publication,
			&mut trace,
			&inputs,
			limits,
		)?;
		verify_eq!(trace.prepared.len(), 1)?;
		verify_eq!(trace.gates.first().or_fail()?.parameters, [angle.to_bits()])?;
		let mut closed = publication.close(limits, usize::MAX, Trace::MATRIX, |_| {})?;
		let mut replay = Trace::default();
		closed.replay(&mut replay)?;
		verify_eq!(replay.gates, trace.gates)?;
		verify_eq!(replay.prepared, trace.prepared)?;
	}
	Ok(())
}

#[gtest]
fn a_large_fixed_lane_leaves_the_allowance_for_a_later_small_one() -> Result<()> {
	let zero = source("qubit c; qubit q; pow(0) @ negctrl @ x c, q; h q;")?;
	let repeated = source("qubit c; qubit q; pow(2) @ negctrl @ x c, q; h q;")?;
	let defaults = InterpreterLimits::default();
	let empty = prepare_dispatch(zero.runnable().or_fail()?, defaults)?;
	verify_eq!(empty.occurrences(), 2)?;
	verify_eq!(empty.gates().count(), 1)?;
	let runnable = repeated.runnable().or_fail()?;
	let scratch = direct::runtime_storage(runnable, 1).or_fail()?;
	let limits = InterpreterLimits {
		call_frames: 1,
		storage_bytes: scratch.checked_add(empty.retained_bytes()).or_fail()?,
		..defaults
	};
	let prepared = prepare_dispatch(runnable, limits)?;
	verify_le!(prepared.retained_bytes(), empty.retained_bytes())?;
	let mut gates = prepared.gates();
	let (id, PreparedGate::Fixed(gate)) = gates.next().or_fail()? else {
		return fail!("expected fixed H");
	};
	verify_eq!(gate.gate, GateKind::H)?;
	verify_true!(gates.next().is_none())?;
	let mut replay = Trace::default();
	direct::run_prepared(
		runnable,
		&prepared,
		&mut replay,
		&RunInputs::default(),
		limits,
	)?;
	verify_eq!(
		replay.gates.iter().map(|g| g.kind).collect::<Vec<_>>(),
		[GateKind::X, GateKind::X, GateKind::H]
	)?;
	verify_eq!(replay.prepared, [(id, addresses(gate))])?;
	// An optional specialization miss changes neither the operation
	// inventory nor its deterministic order for collective agreement.
	let complete = prepare_dispatch(runnable, defaults)?;
	for publication in [&prepared, &complete] {
		let mut shapes = vec![];
		let mut closed = publication.close(limits, usize::MAX, Trace::MATRIX, |op| {
			if let direct::prepared::ProfileOperation::Gate(gate, signs) = op {
				shapes.push((gate, signs.values().collect::<Vec<_>>()));
			}
		})?;
		verify_eq!(
			shapes,
			[
				(GateKind::X, vec![false]),
				(GateKind::H, Vec::<bool>::new())
			]
		)?;
		let mut actual = Trace::default();
		closed.replay(&mut actual)?;
		verify_eq!(actual.gates, replay.gates)?;
	}
	Ok(())
}

fn varied_replay(width: usize, count: i32, numerator: i16) -> Result<()> {
	use crate::{
		classical::{ScalarValue, Width},
		vm::ClassicalValue,
	};
	let angle = f64::from(numerator) / 8.;
	let program = source(&format!(
		"input int i; qubit[{width}] q; x q[i]; if (i == 0) {{ pow({count}) @ ry({angle:?}) q; }} h q[1];"
	))?;
	let runnable = program.runnable().or_fail()?;
	let limits = InterpreterLimits::default();
	let dispatch = prepare_dispatch(runnable, limits)?;
	verify_eq!(dispatch.occurrences(), 2)?;
	let ids = dispatch.gates().map(|(id, _)| id).collect::<Vec<_>>();
	verify_true!(ids.windows(2).all(|pair| pair.first() < pair.last()))?;
	let rotations = dispatch
		.gates()
		.filter_map(|(id, gate)| match gate {
			PreparedGate::Fixed(r) if r.gate == GateKind::Ry => Some(id),
			_ => None,
		})
		.collect::<Vec<_>>();
	verify_eq!(rotations.len(), width)?;
	let h = dispatch
		.gates()
		.find(|(_, gate)| matches!(gate, PreparedGate::Fixed(r) if r.gate == GateKind::H))
		.or_fail()?
		.0;
	let next = prepare_dispatch(runnable, limits)?;
	verify_true!(next.gates().all(|(id, _)| !ids.contains(&id)))?;
	for publication in [&dispatch, &dispatch.clone()] {
		verify_true!(
			publication
				.gates()
				.map(|(id, _)| id)
				.eq(ids.iter().copied())
		)?;
		for i in [0, 1] {
			let mut inputs = RunInputs::default();
			inputs.insert(
				"i",
				ClassicalValue::Scalar(ScalarValue::signed(Width::new(64)?, i)?),
			)?;
			let mut plain = Trace::default();
			let output = direct::run(runnable, &mut plain, &inputs, limits)?;
			let mut replay = Trace::default();
			verify_eq!(
				direct::run_prepared(runnable, publication, &mut replay, &inputs, limits)?,
				output
			)?;
			verify_eq!(replay.gates, plain.gates)?;
			let times = if i == 0 {
				usize::try_from(count.unsigned_abs())?
			} else {
				0
			};
			let mut expected = rotations.repeat(times);
			expected.push(h);
			verify_eq!(
				replay.prepared.iter().map(|r| r.0).collect::<Vec<_>>(),
				expected
			)?;
			verify_eq!(
				replay.gates.first().or_fail()?.targets,
				[usize::try_from(i)?]
			)?;
			for gate in replay.gates.iter().filter(|g| g.kind == GateKind::Ry) {
				verify_eq!(gate.parameters, [angle.to_bits()])?;
				verify_eq!(gate.inverse, count < 0)?;
			}
		}
	}
	Ok(())
}

#[gtest]
fn fixed_lanes_survive_dynamic_takes_and_branch_changes_on_replay() -> Result<()> {
	use proptest::{
		prelude::*,
		test_runner::{Config, RngAlgorithm, TestRng, TestRunner},
	};
	let mut runner = TestRunner::new_with_rng(
		Config {
			failure_persistence: None,
			cases: 48,
			..Config::default()
		},
		TestRng::deterministic_rng(RngAlgorithm::ChaCha),
	);
	runner.run(
		&(2usize..=6, prop_oneof![-4i32..0, 1..=4], -20i16..=20),
		|(width, count, n)| {
			varied_replay(width, count, n).map_err(|e| TestCaseError::fail(e.to_string()))
		},
	)?;
	Ok(())
}

#[gtest]
fn a_detached_block_is_verified_but_no_longer_prepared() -> Result<()> {
	use crate::ssa::{InstructionKind as K, Terminator};
	let initial = source("input bool take; qubit q; if (take) { x q; } else { h q; }")?;
	let limits = InterpreterLimits::default();
	verify_eq!(
		prepare_dispatch(initial.runnable().or_fail()?, limits)?
			.gates()
			.count(),
		2
	)?;
	let mut candidate = initial.program().clone();
	let caller = candidate
		.blocks
		.iter_mut()
		.find(|b| matches!(b.terminator, Some(Terminator::Branch { .. })))
		.or_fail()?;
	let Some(Terminator::Branch {
		then_edge,
		else_edge,
		..
	}) = caller.terminator.take()
	else {
		return fail!("missing branch");
	};
	let from = caller.id;
	caller.terminator = Some(Terminator::Jump(else_edge));
	let detached = candidate
		.blocks
		.get_mut(then_edge.target.index())
		.or_fail()?;
	detached.predecessors.retain(|id| *id != from);
	let checked = candidate.clone().verify(CompileLimits::default())?;
	let prepared = prepare_dispatch(checked.runnable().or_fail()?, limits)?;
	verify_eq!(prepared.gates().count(), 1)?;
	verify_true!(
		matches!(prepared.gates().next(), Some((_, PreparedGate::Fixed(r))) if r.gate == GateKind::H)
	)?;
	let dead = candidate
		.blocks
		.get_mut(then_edge.target.index())
		.or_fail()?;
	let x = dead
		.instructions
		.iter_mut()
		.find(|i| matches!(i.kind, K::Gate { .. }))
		.or_fail()?;
	x.linear_operands.clear();
	verify_true!(candidate.verify(CompileLimits::default()).is_err())
}

#[gtest]
fn checked_takes_specialize_only_static_distinct_operands_and_restore_the_register() -> Result<()> {
	use crate::{
		classical::{ScalarValue, Width},
		vm::{ClassicalValue, RuntimeCause},
	};
	let program = source("input int i; qubit[3] q; x q[i]; cx q[-1], q[0]; h q; cx q[-1], q[i];")?;
	let runnable = program.runnable().or_fail()?;
	let limits = InterpreterLimits::default();
	let prepared = prepare_dispatch(runnable, limits)?;
	verify_eq!(prepared.occurrences(), 2)?;
	verify_eq!(prepared.gates().count(), 4)?;
	let mut inputs = RunInputs::default();
	inputs.insert(
		"i",
		ClassicalValue::Scalar(ScalarValue::signed(Width::new(64)?, 2)?),
	)?;
	let mut replay = Trace::default();
	let error = direct::run_prepared(runnable, &prepared, &mut replay, &inputs, limits)
		.err()
		.or_fail()?;
	verify_true!(matches!(error.cause, RuntimeCause::Alias))?;
	verify_eq!(replay.prepared.len(), 4)?;
	let cx = replay.gates.get(1).or_fail()?;
	verify_eq!(cx.targets, [0])?;
	verify_eq!(
		cx.controls,
		[QuantumControl {
			qubit: 2,
			positive: true
		}]
	)
}

#[gtest]
fn admitted_inputs_belong_to_their_snapshot_and_dynamic_builtin_arguments_stay_live() -> Result<()>
{
	use crate::{
		classical::{FloatWidth, ScalarValue},
		vm::{ClassicalValue, RuntimeCause},
	};
	let checked = source("input float theta; qubit q; rx(theta) q;")?;
	let other = checked.program().clone().verify(CompileLimits::default())?;
	let runnable = checked.runnable().or_fail()?;
	let limits = InterpreterLimits::default();
	let dispatch = prepare_dispatch(runnable, limits)?;
	verify_eq!(dispatch.occurrences(), 0)?;
	for angle in [-0.0, 0.25] {
		let mut inputs = RunInputs::default();
		inputs.insert(
			"theta",
			ClassicalValue::Scalar(ScalarValue::floating(FloatWidth::F64, angle)?),
		)?;
		let mut trace = Trace::default();
		let stale = other.runnable().or_fail()?.admit::<io::Error>(&inputs)?;
		let error = direct::run_admitted(runnable, &dispatch, &mut trace, &stale, limits)
			.err()
			.or_fail()?;
		verify_true!(matches!(
			error.cause,
			RuntimeCause::InvalidVerifiedProgram(_)
		))?;
		verify_true!(trace.gates.is_empty())?;
		let admitted = runnable.admit::<io::Error>(&inputs)?;
		direct::run_admitted(runnable, &dispatch, &mut trace, &admitted, limits)?;
		verify_true!(trace.prepared.is_empty())?;
		verify_eq!(trace.gates.first().or_fail()?.parameters, [angle.to_bits()])?;
	}
	Ok(())
}

#[gtest]
fn fixed_repetition_scales_executions_but_neither_storage_nor_preparation() -> Result<()> {
	use crate::vm::RuntimeCause;
	struct Counter {
		id: DispatchId,
		executions: usize,
	}
	impl QuantumBackend for Counter {
		type Error = io::Error;
		fn apply_prepared_gate(
			&mut self,
			id: DispatchId,
			request: GateRequest<'_>,
		) -> io::Result<()> {
			if id != self.id || request.gate != GateKind::X || request.targets != [0] {
				return Err(io::Error::other("wrong prepared request"));
			}
			self.executions = self.executions.saturating_add(1);
			Ok(())
		}
		fn apply_gate(&mut self, _: GateRequest<'_>) -> io::Result<()> {
			Err(io::Error::other("unexpected dynamic gate"))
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

	let measure = |count: usize, routine: bool| -> Result<_> {
		let program = if routine {
			source(&format!(
				"gate flip a {{ x a; }} qubit q; pow({count}) @ flip q;"
			))?
		} else {
			source(&format!("qubit q; pow({count}) @ x q;"))?
		};
		let runnable = program.runnable().or_fail()?;
		let limits = InterpreterLimits {
			storage_bytes: 4096,
			call_frames: if routine { 2 } else { 1 },
			..InterpreterLimits::default()
		};
		let mut dispatch = None;
		let prepared = allocation_counter::measure(|| {
			dispatch = Some(prepare_dispatch(runnable, limits));
		});
		let dispatch = dispatch.or_fail()??;
		verify_eq!(dispatch.gates().count(), 1)?;
		let mut counter = Counter {
			id: dispatch.gates().next().or_fail()?.0,
			executions: 0,
		};
		let inputs = RunInputs::default();
		let mut output = None;
		let replay = allocation_counter::measure(|| {
			output = Some(direct::run_prepared(
				runnable,
				&dispatch,
				&mut counter,
				&inputs,
				limits,
			));
		});
		verify_eq!(counter.executions, count)?;
		let steps = output.or_fail()??.steps;
		// One step remains for the terminator after the entire broadcast.
		counter.executions = 0;
		let short = InterpreterLimits {
			steps: steps.checked_sub(2).or_fail()?,
			..limits
		};
		let error = direct::run_prepared(runnable, &dispatch, &mut counter, &inputs, short)
			.err()
			.or_fail()?;
		verify_true!(matches!(error.cause, RuntimeCause::StepLimit))?;
		verify_eq!(counter.executions, 0)?;
		verify_le!(usize::try_from(prepared.bytes_max)?, limits.storage_bytes)?;
		verify_le!(usize::try_from(replay.bytes_max)?, limits.storage_bytes)?;
		Ok((
			steps.checked_sub(count).or_fail()?,
			dispatch.retained_bytes(),
			prepared.bytes_max,
			prepared.bytes_total,
			replay.bytes_max,
			replay.bytes_total,
		))
	};
	for routine in [false, true] {
		verify_eq!(measure(1, routine)?, measure(1_000_000, routine)?)?;
	}
	Ok(())
}

#[gtest]
fn the_publication_and_scratch_are_mandatory_even_without_any_lanes() -> Result<()> {
	use crate::vm::RuntimeCause;
	let checked = source("qubit q;")?;
	let entry = checked.runnable().or_fail()?;
	let defaults = InterpreterLimits::default();
	let base = prepare_dispatch(entry, defaults)?.retained_bytes();
	verify_gt!(base, 0)?;
	let scratch = direct::runtime_storage(entry, 1).or_fail()?;
	let exact = InterpreterLimits {
		call_frames: 1,
		storage_bytes: base.checked_add(scratch).or_fail()?,
		..defaults
	};
	verify_eq!(prepare_dispatch(entry, exact)?.retained_bytes(), base)?;
	for storage_bytes in [
		exact.storage_bytes.checked_sub(1).or_fail()?,
		scratch.checked_sub(1).or_fail()?,
	] {
		let error = prepare_dispatch(
			entry,
			InterpreterLimits {
				storage_bytes,
				..exact
			},
		)
		.err()
		.or_fail()?;
		verify_true!(matches!(error.cause, RuntimeCause::StorageLimit))?;
	}
	verify_true!(matches!(
		prepare_dispatch(
			entry,
			InterpreterLimits {
				call_frames: 0,
				..exact
			}
		)
		.err()
		.or_fail()?
		.cause,
		RuntimeCause::FrameLimit
	))?;
	verify_true!(matches!(
		prepare_dispatch(entry, InterpreterLimits { steps: 0, ..exact })
			.err()
			.or_fail()?
			.cause,
		RuntimeCause::StepLimit
	))
}

mod matrices;
mod profiles;

mod closed;
