//! Check the binding stream independently from native profile discovery.
use super::*;
use direct::prepared::AdmissionEvent;
use std::ops::ControlFlow::{Break, Continue};

#[gtest]
fn nested_actuals_and_phases_preserve_signed_zero_in_caller_order() -> Result<()> {
	let program = source(
		"gate leaf(t) a { gphase(t); rz(t) a; }
		gate outer(t) a { leaf(t) a; inv @ leaf(-t) a; }
		qubit[2] q;
		float x = -0.0;
		negctrl @ inv @ outer(x) q[1], q[0];
		pow(0) @ outer(0.25) q[1];",
	)?;
	let limits = InterpreterLimits::default();
	let dispatch = prepare_dispatch(program.runnable().or_fail()?, limits)?;
	let mut values = vec![];
	let mut closed = dispatch.close_observed(limits, usize::MAX, Trace::MATRIX, |event| {
		match event {
			AdmissionEvent::Actual(value) => values.push(("actual", value.to_bits())),
			AdmissionEvent::GateAngle(value) => values.push(("gate", value.to_bits())),
			AdmissionEvent::Phase(value) => values.push(("phase", value.to_bits())),
			_ => {}
		}
		Continue(())
	})?;
	let mut expected = vec![];
	for x in [-0.0f64, 0.25] {
		expected.push(("actual", x.to_bits()));
		for bits in [x.to_bits(), (-x).to_bits()] {
			expected.extend([("actual", bits), ("phase", bits), ("gate", bits)]);
		}
	}
	verify_eq!(values, expected)?;
	let mut trace = Trace::default();
	closed.replay(&mut trace)?;
	verify_eq!(trace.gates.len(), 4)?;
	for (gate, (kind, inverse)) in trace.gates.iter().zip([
		(GateKind::GlobalPhase, false),
		(GateKind::Rz, false),
		(GateKind::Rz, true),
		(GateKind::GlobalPhase, true),
	]) {
		verify_eq!((gate.kind, gate.inverse), (kind, inverse))?;
		verify_eq!(
			gate.controls,
			[QuantumControl {
				qubit: 1,
				positive: false
			}]
		)?;
	}
	Ok(())
}

#[gtest]
fn resolved_counts_controls_and_ordered_operands_follow_the_call_path() -> Result<()> {
	use crate::quantum::ControlState::{One, Zero};
	let program = source(
		"gate pair a,b { cx a,b; }
		def step(qubit a, qubit b, qubit c, qubit d, int n) {
			pow(n) @ negctrl @ ctrl @ pair d,c,b,a;
			pow(n) @ negctrl @ rz(0.25) c,a;
		}
		qubit[4] q;
		int i = 2;
		step(q[i],q[1],q[3],q[0],-3);
		step(q[1],q[i],q[0],q[3],0);",
	)?;
	let limits = InterpreterLimits::default();
	let dispatch = prepare_dispatch(program.runnable().or_fail()?, limits)?;
	let mut procedures = vec![];
	let mut calls = vec![];
	let mut wires = vec![];
	let mut lanes = vec![];
	let mut zeros = 0usize;
	let mut plan = dispatch.close_observed(limits, usize::MAX, Trace::MATRIX, |event| {
		match event {
			AdmissionEvent::Procedure(count) => procedures.push(count),
			AdmissionEvent::Call {
				count,
				adjoint,
				controls,
			} => {
				calls.push((count, adjoint, controls.to_vec()));
			}
			AdmissionEvent::Operand { base, width } => wires.push((base, width)),
			AdmissionEvent::Builtin { count, request } => {
				lanes.push((
					count,
					request.inverse,
					request.controls.to_vec(),
					request.targets.to_vec(),
				));
			}
			AdmissionEvent::ZeroBuiltin => zeros = zeros.saturating_add(1),
			_ => {}
		}
		Continue(())
	})?;
	verify_eq!(procedures, [1, 1])?;
	verify_eq!(
		calls,
		[(3, true, vec![Zero, One]), (0, false, vec![Zero, One])]
	)?;
	// Each procedure supplies its wires, then pair's controls come last.
	// At zero the builtin still binds controls first, without any lane.
	verify_eq!(
		wires,
		[2, 1, 3, 0, 1, 2, 0, 3, 1, 2, 0, 3, 2, 1, 3, 0, 0, 1].map(|wire| (wire, 1))
	)?;
	verify_eq!(
		lanes,
		[(
			3,
			true,
			vec![QuantumControl {
				qubit: 3,
				positive: false
			}],
			vec![2]
		)]
	)?;
	verify_eq!(zeros, 1)?;
	let mut trace = Trace::default();
	plan.replay(&mut trace)?;
	verify_eq!(trace.gates.len(), 6)?;
	let first = trace.gates.first().or_fail()?;
	verify_eq!(first.targets, [2])?;
	verify_eq!(
		first
			.controls
			.iter()
			.map(|ctrl| ctrl.qubit)
			.collect::<Vec<_>>(),
		[0, 3, 1]
	)
}

#[gtest]
fn zero_builtins_bind_angles_and_ordered_intervals_without_emitting_lanes() -> Result<()> {
	let program = source(
		"qubit[3] q;
		pow(0) @ negctrl @ rz(-0.0) q[2],q[0];
		int i = 1;
		float t = 0.25;
		pow(0) @ rz(tan(t)) q[i];",
	)?;
	let limits = InterpreterLimits::default();
	let dispatch = prepare_dispatch(program.runnable().or_fail()?, limits)?;
	let mut angles = vec![];
	let mut wires = vec![];
	let mut zeros = 0usize;
	let mut unexpected = false;
	let mut closed = dispatch.close_observed(limits, usize::MAX, Trace::MATRIX, |event| {
		match event {
			AdmissionEvent::ZeroBuiltin => zeros = zeros.saturating_add(1),
			AdmissionEvent::GateAngle(value) => angles.push(value.to_bits()),
			AdmissionEvent::Operand { base, width } => wires.push((base, width)),
			_ => unexpected = true,
		}
		Continue(())
	})?;
	verify_eq!(zeros, 2)?;
	verify_eq!(angles, [(-0.0f64).to_bits(), 0.25f64.tan().to_bits()])?;
	verify_eq!(wires, [(2, 1), (0, 1), (1, 1)])?;
	verify_false!(unexpected)?;
	let mut trace = Trace::default();
	closed.replay(&mut trace)?;
	verify_true!(trace.gates.is_empty())
}

#[gtest]
fn stopping_observation_omits_remaining_lanes_and_profiles_but_keeps_vm_checks() -> Result<()> {
	let program = source(
		"qubit[8] q;
		float theta = 1.25;
		pow(65) @ rz(theta) q;
		h q;
		output int value = 42;",
	)?;
	let limits = InterpreterLimits::default();
	let dispatch = prepare_dispatch(program.runnable().or_fail()?, limits)?;
	let mut seen = 0usize;
	let mut first = false;
	let closed = dispatch.close_observed(limits, usize::MAX, Trace::MATRIX, |event| {
		first = matches!(event, AdmissionEvent::Builtin { count: 65, .. });
		seen = seen.saturating_add(1);
		Break(())
	})?;
	verify_true!(first)?;
	verify_eq!(seen, 1)?;
	verify_eq!(
		closed.output(),
		dispatch
			.close(limits, usize::MAX, Trace::MATRIX, |_| {})?
			.output()
	)
}

#[gtest]
fn a_fixed_broadcast_observes_each_lane_once_with_constant_storage() -> Result<()> {
	let measure = |count: usize| -> Result<_> {
		let program = source(&format!("qubit[2] q; inv @ pow({count}) @ rz(-0.0) q;"))?;
		let limits = InterpreterLimits::default();
		let dispatch = prepare_dispatch(program.runnable().or_fail()?, limits)?;
		verify_eq!(dispatch.fixed_gates().count(), 2)?;
		let mut result = None;
		let mut lanes = Vec::with_capacity(2);
		let usage = allocation_counter::measure(|| {
			result = Some(
				dispatch.close_observed(limits, usize::MAX, Trace::MATRIX, |event| {
					if let AdmissionEvent::Builtin { count, request } = event {
						lanes.push((
							count,
							request.inverse,
							request.targets.first().copied(),
							request.parameters.first().copied().map(f64::to_bits),
						));
					}
					Continue(())
				}),
			);
		});
		let closed = result.or_fail()??;
		verify_eq!(
			lanes,
			[0, 1].map(|wire| (count, true, Some(wire), Some((-0.0f64).to_bits())))
		)?;
		let peak = closed.peak_bytes();
		let attempt =
			|bytes| dispatch.close_observed(limits, bytes, Trace::MATRIX, |_| Continue(()));
		verify_eq!(attempt(peak)?.output(), closed.output())?;
		let short = attempt(peak.checked_sub(1).or_fail()?).err().or_fail()?;
		verify_true!(matches!(short.cause, crate::vm::RuntimeCause::StorageLimit))?;
		verify_eq!(attempt(peak)?.output(), closed.output())?;
		Ok((
			peak,
			closed.retained_bytes(),
			usage.count_total,
			usage.bytes_total,
			usage.bytes_max,
		))
	};
	let once = measure(1)?;
	verify_eq!(once, measure(65)?)?;
	verify_eq!(once, measure(1_000_000)?)
}

#[gtest]
fn a_zero_procedure_still_binds_its_ignored_row_major_array_by_value() -> Result<()> {
	use crate::ssa::{CallArgument, InstructionKind, RepeatCount, Repetition, Type};
	// QASM exposes array references. Exercise the verified low-level
	// by-value convention with the same typed result as the initializer.
	let original = source(
		"def ignore(int p) {}
        array[int,2,2] values={{-3,4},{2,-1}};
        ignore(0);",
	)?;
	let mut table = original.program().clone();
	let array = table
		.blocks
		.iter()
		.flat_map(|b| &b.instructions)
		.flat_map(|i| &i.results)
		.find(|v| matches!(&v.ty, Type::Array { dimensions,.. } if dimensions == &[2,2]))
		.or_fail()?
		.clone();
	table.slots.iter_mut().find(|s| s.name == "p").or_fail()?.ty = array.ty;
	let (args, modifiers) = table
		.blocks
		.iter_mut()
		.flat_map(|b| &mut b.instructions)
		.find_map(|i| match &mut i.kind {
			InstructionKind::Call {
				arguments,
				modifiers,
				..
			} => Some((arguments, modifiers)),
			_ => None,
		})
		.or_fail()?;
	*args.first_mut().or_fail()? = CallArgument::Value(array.id);
	modifiers.repeat = Repetition::Fixed(RepeatCount::ONE.checked_mul(0)?);
	let checked =
		table.verify_with_captures(original.captures().clone(), CompileLimits::default())?;
	let limits = InterpreterLimits::default();
	let dispatch = prepare_dispatch(checked.runnable().or_fail()?, limits)?;
	let mut arguments = vec![];
	let mut counts = vec![];
	dispatch.close_observed(limits, usize::MAX, Trace::MATRIX, |event| {
		match event {
			AdmissionEvent::Procedure(count) => counts.push(count),
			AdmissionEvent::ProcedureValue(values) => arguments.push(values.to_vec()),
			_ => {}
		}
		Continue(())
	})?;
	verify_eq!(counts, [0])?;
	let [values] = arguments.as_slice() else {
		return fail!("one array expected");
	};
	let actual = values
		.iter()
		.map(crate::classical::ScalarValue::to_i128)
		.collect::<std::result::Result<Vec<_>, _>>()?;
	verify_eq!(actual, [-3, 4, 2, -1])
}
