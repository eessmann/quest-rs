//! Source edits observed at caller admission and backend dispatch.
use super::{Gate, GateEdit};
use crate::{
	GateKind, SourceId, SourceSnapshot,
	semantic::CompileLimits,
	ssa::{BlockHandle, RoutineBody, VerifiedRoutineProgram},
	syntax::parse_source,
	vm::{
		GateRequest, InterpreterLimits, QuantumBackend, RunInputs,
		direct::{self, prepared::prepare_dispatch},
	},
};
use googletest::prelude::*;
use std::io;

fn linked(source: &str) -> Result<VerifiedRoutineProgram> {
	let text = SourceSnapshot::new(SourceId::new(1), "edited", source);
	Ok(crate::semantic::linked(
		&parse_source(&text)?,
		CompileLimits::default(),
	)?)
}

fn block(owner: &VerifiedRoutineProgram, name: &str) -> Result<BlockHandle> {
	let row = owner
		.program()
		.routines
		.iter()
		.find(|row| row.name == name)
		.or_fail()?;
	let id = match &row.body {
		RoutineBody::Coherent(body) => body.bindings,
		RoutineBody::ControlFlow { .. } => None,
	};
	owner.block_handle(id.or_fail()?).or_fail()
}

type Request = (Vec<u64>, Vec<usize>, Vec<(usize, bool)>, bool);
#[derive(Default)]
struct Trace(Vec<GateKind>, Vec<Request>);

impl QuantumBackend for Trace {
	type Error = io::Error;
	fn apply_gate(&mut self, request: GateRequest<'_>) -> io::Result<()> {
		self.0.push(request.gate);
		self.1.push((
			request.parameters.iter().map(|n| n.to_bits()).collect(),
			request.targets.to_vec(),
			request
				.controls
				.iter()
				.map(|c| (c.qubit, c.positive))
				.collect(),
			request.inverse,
		));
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
fn deleting_a_pair_preserves_source_steps_and_removes_only_replay() -> Result<()> {
	let source = "gate pair a { x a; x a; } qubit q; pair q;";
	let original = linked(source)?;
	let handle = block(&original, "pair")?;
	let edited = original.edit_gates(
		&[GateEdit {
			block: handle,
			positions: vec![0, 1],
			gates: vec![],
			interface: None,
		}],
		CompileLimits::default(),
	)?;
	let [rewrite] = edited.rewrites.as_slice() else {
		return fail!("one deletion");
	};
	verify_true!(rewrite.outputs.is_empty())?;
	verify_eq!(rewrite.inputs.len(), 2)?;
	for (index, input) in rewrite.inputs.iter().enumerate() {
		verify_eq!(input.block, handle.id())?;
		verify_eq!(input.instruction, index)?;
		verify_eq!(
			input.span.or_fail()?.range().start,
			source.match_indices("x a").nth(index).or_fail()?.0
		)?;
	}
	verify_ne!(original.snapshot(), edited.program.snapshot())?;
	for (owner, count) in [(&original, 2usize), (&edited.program, 0)] {
		let entry = owner.runnable().or_fail()?;
		let limits = InterpreterLimits::default();
		let prepared = prepare_dispatch(entry, limits)?;
		verify_eq!(prepared.gates().count(), count)?;
		let mut trace = Trace::default();
		let inputs = RunInputs::default();
		let result = direct::run(entry, &mut trace, &inputs, limits)?;
		verify_eq!(trace.0, vec![GateKind::X; count])?;
		// Four steps through the call, three for entry/block/return,
		// two source instructions with one dispatch each, then CFG return.
		verify_eq!(result.steps, 12usize.checked_add(count).or_fail()?)?;
		// One short of admission. The cost of an empty replacement
		// still contains both original dispatch checks.
		let short = InterpreterLimits {
			steps: result.steps.checked_sub(2).or_fail()?,
			..limits
		};
		let mut refused = Trace::default();
		let err = direct::run_prepared(entry, &prepared, &mut refused, &inputs, short)
			.err()
			.or_fail()?;
		verify_true!(matches!(err.cause, crate::vm::RuntimeCause::StepLimit))?;
		verify_true!(refused.0.is_empty())?;
		let mut replay = Trace::default();
		verify_eq!(
			direct::run_prepared(entry, &prepared, &mut replay, &inputs, limits)?,
			result
		)?;
		verify_eq!(replay.0, trace.0)?;
	}
	Ok(())
}

fn qubits(owner: &VerifiedRoutineProgram, name: &str) -> Result<Vec<super::Wire>> {
	let row = owner
		.program()
		.routines
		.iter()
		.find(|row| row.name == name)
		.or_fail()?;
	Ok(row
		.parameters
		.iter()
		.filter(|id| {
			owner
				.program()
				.slots
				.get(id.index())
				.is_some_and(|slot| slot.ty == crate::ssa::Type::Qubit(1))
		})
		.map(|id| (*id, 0))
		.collect())
}

#[gtest]
fn an_adjoint_replays_the_edited_word_with_signed_controls_and_phase_ties() -> Result<()> {
	use crate::{
		GateKind::{GlobalPhase, H, X, Z},
		quantum::ControlState::Zero,
	};
	let text = "gate flip a,b { gphase(0.125); negctrl @ x a,b; gphase(0.25); gphase(-0.5); } qubit[4] q; inv @ ctrl @ negctrl @ flip q[2],q[0],q[3],q[1];";
	let owner = linked(text)?;
	let handle = block(&owner, "flip")?;
	let gates = owner
		.static_gates(handle, &mut CompileLimits::default())?
		.or_fail()?;
	let wires = gates
		.first()
		.and_then(Option::as_ref)
		.or_fail()?
		.wires()
		.collect::<Vec<_>>();
	verify_eq!(wires, qubits(&owner, "flip")?)?;
	let mut interface = wires.clone();
	interface.reverse();
	let edit = |owner: &VerifiedRoutineProgram,
	            positions: Vec<usize>,
	            kinds: Vec<GateKind>|
	 -> Result<_> {
		let origin = *positions.first().or_fail()?;
		Ok(owner.edit_gates(
			&[GateEdit {
				block: block(owner, "flip")?,
				positions,
				interface: Some(interface.clone()),
				gates: kinds
					.into_iter()
					.map(|gate| Gate {
						origin,
						kind: gate,
						arguments: vec![],
						wires: wires.clone(),
						controls: vec![Zero],
						adjoint: false,
					})
					.collect(),
			}],
			CompileLimits::default(),
		)?)
	};
	let expanded = edit(&owner, vec![0], vec![H, Z, H])?;
	let reduced = edit(&expanded.program, vec![0, 1, 2], vec![X])?;
	let inputs = &reduced.rewrites.first().or_fail()?.inputs;
	verify_eq!(inputs.len(), 3)?;
	for (index, input) in inputs.iter().enumerate() {
		verify_eq!(input.instruction, index)?;
		verify_eq!(
			input.span.or_fail()?.range().start,
			text.find("negctrl").or_fail()?
		)?;
	}
	let limits = InterpreterLimits::default();
	let run = RunInputs::default();
	let initial = direct::run(
		owner.runnable().or_fail()?,
		&mut Trace::default(),
		&run,
		limits,
	)?;
	for (result, word) in [(&expanded, vec![H, Z, H]), (&reduced, vec![X])] {
		let entry = result.program.runnable().or_fail()?;
		let dispatch = prepare_dispatch(entry, limits)?;
		verify_eq!(
			dispatch.gates().count(),
			3usize.checked_add(word.len()).or_fail()?
		)?;
		verify_eq!(
			result.rewrites.first().or_fail()?.outputs.len(),
			2usize.checked_mul(word.len()).or_fail()?
		)?;
		let changed = &result.program;
		let view = changed
			.static_gates(block(changed, "flip")?, &mut CompileLimits::default())?
			.or_fail()?;
		let outputs = view
			.iter()
			.flatten()
			.flat_map(|gate| gate.item.linear_results.iter().map(|v| v.id))
			.collect::<Vec<_>>();
		// The report interface is target then control for each emission.
		verify_eq!(&result.rewrites.first().or_fail()?.outputs, &outputs)?;
		let outer = vec![(2, true), (0, false)];
		let phase = |value: f64| (vec![value.to_bits()], vec![], outer.clone(), true);
		let gates = [GlobalPhase, GlobalPhase]
			.into_iter()
			.chain(word.iter().copied())
			.chain([GlobalPhase])
			.collect::<Vec<_>>();
		let details = [phase(-0.5), phase(0.25)]
			.into_iter()
			.chain(word.iter().map(|_| {
				(
					vec![],
					vec![1],
					vec![(2, true), (0, false), (3, false)],
					true,
				)
			}))
			.chain([phase(0.125)])
			.collect::<Vec<_>>();
		for prepared in [false, true] {
			let mut trace = Trace::default();
			let output = if prepared {
				direct::run_prepared(entry, &dispatch, &mut trace, &run, limits)?
			} else {
				direct::run(entry, &mut trace, &run, limits)?
			};
			verify_eq!(trace.0, gates)?;
			verify_eq!(trace.1, details)?;
			verify_eq!(
				output.steps,
				initial
					.steps
					.checked_add(word.len())
					.and_then(|n| n.checked_sub(1))
					.or_fail()?
			)?;
		}
	}
	Ok(())
}

fn delete(block: BlockHandle, positions: Vec<usize>) -> GateEdit {
	GateEdit {
		block,
		positions,
		gates: vec![],
		interface: None,
	}
}

#[gtest]
fn a_window_may_skip_only_disjoint_static_gates() -> Result<()> {
	let text = "gate child q { h q; }
        gate sample(t) a,b {
            x a; h b; x a;
            x a; h a; x a;
            child b; x a; gphase(0.5); x a;
            barrier b; x a; cx b[int(t)],b[int(t)-1]; x a;
            pow(2) @ h b; x a; h b[int(t)]; x a;
        } qubit a; qubit b; sample(0.0) a,b;";
	let owner = linked(text)?;
	let handle = block(&owner, "sample")?;
	let limits = CompileLimits::default();
	for positions in [
		vec![3, 5],
		vec![5, 7],
		vec![7, 8],
		vec![8, 9],
		vec![9, 10],
		vec![10, 12],
		vec![12, 14],
		vec![13],
		vec![6],
		vec![11],
		vec![0, 0],
		vec![2, 0],
		vec![],
	] {
		verify_true!(
			owner
				.edit_gates(&[delete(handle, positions.clone())], limits)
				.is_err()
		)
		.with_failure_message(|| format!("{positions:?}"))?;
	}
	let edited = owner.edit_gates(&[delete(handle, vec![0, 2])], limits)?;
	let position = text.find("barrier").or_fail()?;
	let expected = barrier_step(&owner, false, position)?;
	for prepared in [false, true] {
		verify_eq!(barrier_step(&edited.program, prepared, position)?, expected)?;
	}
	Ok(())
}

fn barrier_step(owner: &VerifiedRoutineProgram, prepared: bool, position: usize) -> Result<usize> {
	use crate::vm::RuntimeCause;
	let entry = owner.runnable().or_fail()?;
	let limits = InterpreterLimits::default();
	let dispatch = prepare_dispatch(entry, limits)?;
	let inputs = RunInputs::default();
	for steps in 1..=64 {
		let mut trace = Trace::default();
		let limits = InterpreterLimits { steps, ..limits };
		let err = if prepared {
			direct::run_prepared(entry, &dispatch, &mut trace, &inputs, limits)
		} else {
			direct::run(entry, &mut trace, &inputs, limits)
		}
		.err()
		.or_fail()?;
		verify_true!(trace.0.is_empty())?;
		match err.cause {
			RuntimeCause::StepLimit => (),
			RuntimeCause::InvalidVerifiedProgram("barrier inside unitary gate") => {
				verify_eq!(err.span.or_fail()?.range().start, position)?;
				return Ok(steps);
			}
			cause => fail!("unexpected failure {cause:?}")?,
		}
	}
	Err(io::Error::other("barrier not reached").into())
}

#[gtest]
fn deleted_argument_arithmetic_fails_at_the_original_step_on_the_last_shared_path() -> Result<()> {
	use crate::{classical::ValueError, vm::RuntimeCause};
	// The unedited fixture reaches the last division at step 37,874.
	// Every level loses one replay per completed leaf beneath it.
	// The still active right spine has yet to debit 1+2+...+512.
	const EXACT: usize = 37_874 - (10 * 1024 - 1023);
	const SHARED: &str = include_str!("../../../vm/reference/corpus/runner/shared.qasm");
	let owner = linked(SHARED)?;
	let edited = owner.edit_gates(
		&[delete(block(&owner, "leaf")?, vec![1])],
		CompileLimits::default(),
	)?;
	let inputs = RunInputs::default();
	let limits = InterpreterLimits::default();
	let run = edited.program.runnable().or_fail()?;
	let dispatch = prepare_dispatch(run, limits)?;
	verify_eq!(dispatch.gates().count(), 1)?;
	let mut original = Trace::default();
	let expected = direct::run(owner.runnable().or_fail()?, &mut original, &inputs, limits)
		.err()
		.or_fail()?;
	verify_true!(matches!(
		expected.cause,
		RuntimeCause::Value(ValueError::DivisionByZero)
	))?;
	verify_true!(original.0.is_empty())?;
	for steps in [EXACT - 1, EXACT] {
		for prepared in [false, true] {
			let mut trace = Trace::default();
			let limits = InterpreterLimits { steps, ..limits };
			let err = if prepared {
				direct::run_prepared(run, &dispatch, &mut trace, &inputs, limits)
			} else {
				direct::run(run, &mut trace, &inputs, limits)
			}
			.err()
			.or_fail()?;
			verify_true!(trace.0.is_empty())?;
			verify_true!(matches!(
				(steps == EXACT, &err.cause),
				(true, RuntimeCause::Value(ValueError::DivisionByZero))
					| (false, RuntimeCause::StepLimit)
			))?;
			verify_eq!(err.context, expected.context)?;
			verify_eq!(err.span, expected.span)?;
			verify_eq!(err.instruction, expected.instruction)?;
		}
	}
	Ok(())
}

#[derive(Default)]
struct Count {
	direct: usize,
	prepared: usize,
}
impl QuantumBackend for Count {
	type Error = io::Error;
	fn apply_gate(&mut self, request: GateRequest<'_>) -> io::Result<()> {
		if request.gate != GateKind::S || request.targets != [0] {
			return Err(io::Error::other("unexpected gate"));
		}
		self.direct = self.direct.saturating_add(1);
		Ok(())
	}
	fn apply_prepared_gate(
		&mut self,
		_: crate::vm::DispatchId,
		request: GateRequest<'_>,
	) -> io::Result<()> {
		self.prepared = self.prepared.saturating_add(1);
		self.apply_gate(request)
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

fn phase_pair(owner: &VerifiedRoutineProgram) -> Result<GateEdit> {
	let wires = qubits(owner, "turn")?;
	let gate = || Gate {
		origin: 0,
		kind: GateKind::S,
		arguments: vec![],
		wires: wires.clone(),
		controls: vec![],
		adjoint: false,
	};
	Ok(GateEdit {
		block: block(owner, "turn")?,
		positions: vec![0],
		gates: vec![gate(), gate()],
		interface: None,
	})
}

const TURN: &str = "gate turn a { z a; } qubit q; pow(1) @ turn q;";

#[gtest]
fn admission_charges_the_original_once_and_the_two_emissions_per_repetition() -> Result<()> {
	use crate::vm::RuntimeCause;
	let run = RunInputs::default();
	let mut storage = None;
	for count in [0usize, 1, 1_000_000] {
		let source = linked(&TURN.replace("pow(1)", &format!("pow({count})")))?;
		let program = source
			.edit_gates(&[phase_pair(&source)?], CompileLimits::default())?
			.program;
		let entry = program.runnable().or_fail()?;
		// Five CFG steps through the call, three for entry/block/return,
		// two to admit the source Z, two S requests per repeat, CFG return.
		let calls = count.checked_mul(2).or_fail()?;
		let limits = InterpreterLimits {
			steps: calls.checked_add(11).or_fail()?,
			storage_bytes: 32 * 1024,
			..InterpreterLimits::default()
		};
		let dispatch = prepare_dispatch(entry, limits)?;
		verify_eq!(dispatch.gates().count(), if count == 0 { 0 } else { 2 })?;
		if count != 0 {
			verify_eq!(
				*storage.get_or_insert_with(|| dispatch.retained_bytes()),
				dispatch.retained_bytes()
			)?;
		}
		for prepared in [false, true] {
			let execute = |trace: &mut Count, limits| {
				if prepared {
					direct::run_prepared(entry, &dispatch, trace, &run, limits)
				} else {
					direct::run(entry, trace, &run, limits)
				}
			};
			let mut trace = Count::default();
			// One short of admitting the call, excluding the CFG return.
			let error = execute(
				&mut trace,
				InterpreterLimits {
					steps: calls.checked_add(9).or_fail()?,
					..limits
				},
			)
			.err()
			.or_fail()?;
			verify_true!(matches!(error.cause, RuntimeCause::StepLimit))?;
			verify_eq!(trace.direct, 0)?;
			let result = execute(&mut trace, limits)?;
			verify_eq!(trace.direct, calls)?;
			verify_eq!(trace.prepared, if prepared { calls } else { 0 })?;
			verify_eq!(result.steps, limits.steps)?;
		}
	}
	Ok(())
}

const PULSE: &str = "gate unused a { x a; } gate child a { h a; }
    gate pulse(t) a,b { rz(1) a; rx(t) b; gphase(0.25); child a; inv @ child b; }
    qubit q; qubit p; pulse(-0.0) p,q;";

fn rotations(owner: &VerifiedRoutineProgram, extra: &[bool]) -> Result<GateEdit> {
	let handle = block(owner, "pulse")?;
	let view = owner
		.static_gates(handle, &mut CompileLimits::default())?
		.or_fail()?;
	let wires = qubits(owner, "pulse")?;
	let rotation = |origin: usize| -> Result<Gate> {
		let item = view.get(origin).and_then(Option::as_ref).or_fail()?.item;
		let (gate, arguments) = match &item.operation {
			crate::ssa::CoherentOperation::Gate { gate, angles } => Some((*gate, angles)),
			_ => None,
		}
		.or_fail()?;
		let arguments = arguments
			.iter()
			.filter_map(|a| match a {
				crate::ssa::RoutineAngle::Value(id) => Some(*id),
				_ => None,
			})
			.collect();
		Ok(Gate {
			origin,
			kind: gate,
			arguments,
			wires: vec![*wires.get(origin).or_fail()?],
			controls: vec![],
			adjoint: false,
		})
	};
	let mut gates = vec![rotation(0)?];
	for &second in extra {
		for adjoint in [false, true] {
			let mut gate = rotation(usize::from(second))?;
			gate.adjoint = adjoint;
			gates.push(gate);
		}
	}
	gates.push(rotation(1)?);
	Ok(GateEdit {
		block: handle,
		positions: vec![0, 1],
		gates,
		interface: Some(wires),
	})
}

fn projected_calls(owner: &VerifiedRoutineProgram, extra: &[bool]) -> Result<()> {
	use GateKind::{GlobalPhase, H, Rx, Rz};
	let edit = rotations(owner, extra)?;
	let changed = owner.edit_gates(&[edit], CompileLimits::default())?.program;
	let compact = changed.prune(&[], CompileLimits::default())?;
	verify_ne!(compact.snapshot(), changed.snapshot())?;
	let mut expected = vec![Rz];
	let mut bindings = vec![(vec![1.0_f64.to_bits()], vec![1], vec![], false)];
	for &second in extra {
		for inverse in [false, true] {
			expected.push(if second { Rx } else { Rz });
			let angle = if second { -0.0_f64 } else { 1.0 };
			bindings.push((
				vec![angle.to_bits()],
				vec![usize::from(!second)],
				vec![],
				inverse,
			));
		}
	}
	expected.extend([Rx, GlobalPhase, H, H]);
	bindings.extend([
		(vec![(-0.0_f64).to_bits()], vec![0], vec![], false),
		(vec![0.25_f64.to_bits()], vec![], vec![], false),
		(vec![], vec![1], vec![], false),
		(vec![], vec![0], vec![], true),
	]);
	let entry = compact.runnable().or_fail()?;
	let limits = InterpreterLimits::default();
	let prepared = prepare_dispatch(entry, limits)?;
	// Each edited source argument is checked once, including when its
	// projected uses form arbitrarily many cancelling inverse pairs.
	let mut angles = vec![];
	prepared.close_observed(limits, usize::MAX, Trace::MATRIX, |event| {
		if let direct::prepared::AdmissionEvent::GateAngle(value) = event {
			angles.push(value.to_bits());
		}
		std::ops::ControlFlow::Continue(())
	})?;
	verify_eq!(angles, [1.0_f64.to_bits(), (-0.0_f64).to_bits()])?;
	verify_eq!(
		prepared.gates().count(),
		expected.len().checked_sub(1).or_fail()?
	)?;
	let mut trace = Trace::default();
	direct::run_prepared(entry, &prepared, &mut trace, &RunInputs::default(), limits)?;
	verify_eq!(trace.0, expected)?;
	verify_eq!(trace.1, bindings)
}

#[gtest]
fn generated_edits_rebase_both_converted_and_bound_angles_through_pruning() -> Result<()> {
	use proptest::test_runner::{TestCaseError, TestRunner};
	let owner = linked(PULSE)?;
	let cases = proptest::collection::vec(proptest::bool::ANY, 0..=8);
	TestRunner::deterministic().run(&cases, |extra| {
		projected_calls(&owner, &extra).map_err(|error| TestCaseError::fail(error.to_string()))
	})?;
	Ok(())
}

#[gtest]
fn a_changed_correspondence_invalidates_the_candidate_even_in_an_unused_definition() -> Result<()> {
	use crate::ssa::{
		CoherentOperation as Op, RoutineAngle,
		bindings::{Action, Site},
	};
	let owner = linked(PULSE.split_once("qubit q").or_fail()?.0)?;
	let limits = CompileLimits::default();
	let unused = owner
		.edit_gates(&[rotations(&owner, &[])?], limits)?
		.program;
	let handle = block(&unused, "pulse")?;
	let id = unused.block(handle).or_fail()?.region;
	for fault in 0..11 {
		let mut candidate = unused.program().clone();
		let record = candidate
			.source
			.get_mut(handle.id().index())
			.and_then(Option::as_mut)
			.or_fail()?;
		let mut sites = record
			.path
			.iter_mut()
			.flat_map(|b| &mut b.steps)
			.filter_map(|step| match &mut step.action {
				Action::Quantum {
					site: Site::Edited(site),
					..
				} => Some((site, &mut step.scalars)),
				_ => None,
			});
		let (deleted, conversions) = sites.next().or_fail()?;
		let (anchor, _) = sites.next().or_fail()?;
		let row = candidate.routines.get_mut(id.index()).or_fail()?;
		let RoutineBody::Coherent(body) = &mut row.body else {
			return fail!("expected pulse");
		};
		let [first, second, call, other] = body.instructions.as_mut_slice() else {
			return fail!("expected two rotations and two calls");
		};
		let (Op::Gate { angles: left, .. }, Op::Gate { angles: right, .. }) =
			(&mut first.operation, &mut second.operation)
		else {
			return fail!("expected rotations");
		};
		match fault {
			0 => anchor.start = 1,
			1 => {
				anchor.emissions.pop();
			}
			2 => conversions.end = conversions.start,
			3 => deleted.radians.clear(),
			4 => *left.first_mut().or_fail()? = right.first().or_fail()?.clone(),
			5 => {
				*left.first_mut().or_fail()? = RoutineAngle::Bound {
					radians: 1.0,
					target: None,
				}
			}
			6 => first.span = second.span,
			7 => body.phase.first_mut().or_fail()?.before_instruction = 1,
			8 => std::mem::swap(call, other),
			9 => first.modifiers.adjoint = true,
			_ => {
				*anchor
					.emissions
					.first_mut()
					.or_fail()?
					.operands
					.first_mut()
					.or_fail()? = (usize::MAX, 0);
			}
		}
		verify_true!(candidate.verify(limits).is_err())
			.with_failure_message(|| format!("fault {fault}"))?;
	}
	Ok(())
}

#[gtest]
fn failed_edits_preserve_the_input_and_success_requires_a_new_dispatch() -> Result<()> {
	let owner = linked(TURN)?;
	let limits = CompileLimits::default();
	let edits = [phase_pair(&owner)?];
	verify_eq!(
		owner.edit_gates(&[], limits)?.program.snapshot(),
		owner.snapshot()
	)?;
	let run_limits = InterpreterLimits::default();
	let old = prepare_dispatch(owner.runnable().or_fail()?, run_limits)?;
	for nodes in [true, false] {
		let at = |n| {
			if nodes {
				CompileLimits { nodes: n, ..limits }
			} else {
				CompileLimits {
					storage_bytes: n,
					..limits
				}
			}
		};
		let mut short = 0usize;
		let mut exact = if nodes {
			limits.nodes
		} else {
			limits.storage_bytes
		};
		while short.saturating_add(1) < exact {
			let mid = usize::midpoint(short, exact);
			if owner.edit_gates(&edits, at(mid)).is_ok() {
				exact = mid;
			} else {
				short = mid;
			}
		}
		let error = owner.edit_gates(&edits, at(short)).err().or_fail()?;
		let resource = if nodes {
			crate::diagnostic::ResourceKind::CompileNodes
		} else {
			crate::diagnostic::ResourceKind::StorageBytes
		};
		verify_eq!(error.resource.or_fail()?.resource, resource)?;
		let changed = owner.edit_gates(&edits, at(exact))?.program;
		verify_true!(changed.edit_gates(&edits, limits).is_err())?;
		let inputs = RunInputs::default();
		let mut trace = Trace::default();
		verify_true!(
			direct::run_prepared(
				changed.runnable().or_fail()?,
				&old,
				&mut trace,
				&inputs,
				run_limits
			)
			.is_err()
		)?;
		verify_true!(trace.0.is_empty())?;
		direct::run_prepared(
			owner.runnable().or_fail()?,
			&old,
			&mut trace,
			&inputs,
			run_limits,
		)?;
		verify_eq!(trace.0, [GateKind::Z])?;
	}
	Ok(())
}

#[gtest]
fn only_ordered_selected_wires_and_angles_can_supply_replacements() -> Result<()> {
	let owner = linked(PULSE)?;
	let other = linked(PULSE)?;
	for fault in 0..6 {
		let mut edit = rotations(&owner, &[])?;
		let first = edit.gates.first_mut().or_fail()?;
		match fault {
			0 => first.wires = qubits(&other, "pulse")?,
			1 => first.wires.first_mut().or_fail()?.1 = 1,
			2 => {
				first.arguments = rotations(&other, &[])?
					.gates
					.first()
					.or_fail()?
					.arguments
					.clone();
			}
			3 => edit.interface.as_mut().or_fail()?.reverse(),
			4 => first.origin = 2,
			_ => edit
				.interface
				.as_mut()
				.or_fail()?
				.push(*first.wires.first().or_fail()?),
		}
		let result = owner.edit_gates(&[edit], CompileLimits::default());
		verify_eq!(result.is_ok(), fault == 3)?;
	}
	Ok(())
}
