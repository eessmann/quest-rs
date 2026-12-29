//! Check the binding stream independently from native profile discovery.
use super::*;
use direct::prepared::AdmissionEvent;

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
	let mut closed =
		dispatch.close_observed(limits, usize::MAX, Trace::MATRIX, |event| match event {
			AdmissionEvent::Actual(value) => values.push(("actual", value.to_bits())),
			AdmissionEvent::GateAngle(value) => values.push(("gate", value.to_bits())),
			AdmissionEvent::Phase(value) => values.push(("phase", value.to_bits())),
			_ => {}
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
	let mut plan =
		dispatch.close_observed(limits, usize::MAX, Trace::MATRIX, |event| match event {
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
		})?;
	verify_eq!(procedures, [1, 1])?;
	verify_eq!(
		calls,
		[(3, true, vec![Zero, One]), (0, false, vec![Zero, One])]
	)?;
	// Call operands are in signature order with explicit controls last.
	verify_eq!(wires, [1, 2, 0, 3, 2, 1, 3, 0].map(|wire| (wire, 1)))?;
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
	verify_eq!(trace.gates[0].targets, [2])?;
	verify_eq!(
		trace.gates[0]
			.controls
			.iter()
			.map(|ctrl| ctrl.qubit)
			.collect::<Vec<_>>(),
		[0, 3, 1]
	)
}
