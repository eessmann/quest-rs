//! Rebind the same typed numerical routine to two different wire tuples.
use super::*;
use crate::{
	Angle, MatrixPolicy, Numerical, NumericalOperator, Routine,
	quantum::{Control, ControlState, QuantumRegionBuilder},
	routine::link::{Import, link},
	ssa::{CallArgument, CallModifiers, InstructionKind as K},
};

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Matrix {
	pub capture: usize,
	pub evidence: [u64; 3],
	pub targets: Vec<usize>,
	pub controls: Vec<QuantumControl>,
	pub adjoint: bool,
}

fn bind(
	[a, b, c, d]: [usize; 4],
	[outer, local, adjoint, admitted]: [bool; 4],
) -> Result<(VerifiedRoutineProgram, [u64; 3])> {
	let policy = MatrixPolicy::default();
	let limits = CompileLimits::default();
	let state = |positive| {
		if positive {
			ControlState::One
		} else {
			ControlState::Zero
		}
	};
	let mut body = QuantumRegionBuilder::new(3, 0)?;
	let matrix = NumericalOperator::from_fn(4, policy, |r, c| f64::from(r == c).into())?;
	let matrix = if admitted {
		matrix.admit_unitary(0.0, policy, 1024)?
	} else {
		matrix
	};
	let evidence = matrix.evidence_identity();
	let controls = [Control::new(body.qubit(2)?, state(local))];
	body.numerical(matrix, &[body.qubit(0)?, body.qubit(1)?], &controls)?;
	body.global_phase(Angle::radians(0.375)?, &controls)?;
	let routine = Routine::<Numerical>::from_region(&body.finish()?, 0.0, policy, limits)?
		.controlled(&[state(outer)], limits)?;
	let base = source(&format!(
		"qubit[4] q; barrier q[{a}], q[{b}], q[{c}], q[{d}]; barrier q[{d}], q[{c}], q[{b}], q[{a}];"
	))?;
	let mut program = base.program().clone();
	let imported = program.routine_id(program.routines.len());
	let sites = program
		.blocks
		.iter_mut()
		.flat_map(|block| &mut block.instructions)
		.filter(|item| matches!(item.kind, K::Barrier { .. }));
	for (site, direction) in sites.zip([adjoint, !adjoint]) {
		site.kind = K::Call {
			region: imported,
			arguments: vec![CallArgument::Quantum; 4],
			modifiers: CallModifiers {
				adjoint: direction,
				..CallModifiers::default()
			},
			memory: None,
		};
	}
	let linked = link(
		&program,
		base.captures(),
		&[Import::new(imported, &routine)],
		limits,
	)?;
	Ok((linked.verified().clone(), evidence))
}

fn replay(wires: [usize; 4], flags: [bool; 4]) -> Result<()> {
	let (program, evidence) = bind(wires, flags)?;
	let [a, b, c, d] = wires;
	let [outer, local, adjoint, _] = flags;
	let entry = program.runnable().or_fail()?;
	let inputs = RunInputs::default();
	let limits = InterpreterLimits::default();
	let dispatch = prepare_dispatch(entry, limits)?;
	let mut plain = Trace::default();
	let mut replay = Trace::default();
	let output = direct::run(entry, &mut plain, &inputs, limits)?;
	verify_eq!(
		direct::run_prepared(entry, &dispatch, &mut replay, &inputs, limits)?,
		output
	)?;
	verify_eq!(plain.matrices, replay.matrices)?;
	verify_eq!(plain.gates, replay.gates)?;
	let mut closed = dispatch.close(limits, usize::MAX, Trace::MATRIX, |_| {})?;
	let mut actual = Trace::default();
	closed.replay(&mut actual)?;
	verify_eq!(actual.matrices, plain.matrices)?;
	verify_eq!(actual.gates, plain.gates)?;
	verify_eq!(closed.matrices().len(), 1)?;
	verify_eq!(
		closed.matrices().next().or_fail()?.2,
		[outer, local].as_slice()
	)?;

	let mut matrices = dispatch.matrices();
	let (capture, operator, signs) = matrices.next().or_fail()?;
	verify_true!(matrices.next().is_none())?;
	verify_eq!(signs, [outer, local].as_slice())?;
	verify_eq!(operator.evidence_identity(), evidence)?;
	let mut gates = dispatch.gates();
	let (lane, gate) = gates.next().or_fail()?;
	verify_true!(matches!(gate, PreparedGate::LateBound))?;
	verify_true!(gates.next().is_none())?;
	verify_eq!(
		replay.prepared.iter().map(|op| op.0).collect::<Vec<_>>(),
		[lane; 2]
	)?;
	let controls = |x, y| {
		vec![
			QuantumControl {
				qubit: x,
				positive: outer,
			},
			QuantumControl {
				qubit: y,
				positive: local,
			},
		]
	};
	let bindings = [
		(vec![a, b], controls(d, c), adjoint),
		(vec![d, c], controls(a, b), !adjoint),
	];
	verify_eq!(
		replay.matrices,
		bindings.clone().map(|(targets, controls, adjoint)| Matrix {
			capture,
			evidence,
			targets,
			controls,
			adjoint
		})
	)?;
	verify_eq!(
		replay.gates,
		bindings.map(|(_, controls, inverse)| Gate {
			kind: GateKind::GlobalPhase,
			parameters: vec![0.375_f64.to_bits()],
			targets: vec![],
			controls,
			inverse,
		})
	)
}

#[gtest]
fn shared_matrix_and_phase_rebind_wires_signs_and_direction_per_call() -> Result<()> {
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
		&(Just([0usize, 1, 2, 3]).prop_shuffle(), any::<[bool; 4]>()),
		|(wires, flags)| replay(wires, flags).map_err(|e| TestCaseError::fail(e.to_string())),
	)?;
	Ok(())
}
