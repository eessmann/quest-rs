//! Real verified payload requests after loading, with independent complex columns.
#![expect(
	clippy::arithmetic_side_effects,
	reason = "Bounded complex products and division by 64 in the independent oracle"
)]
use super::{C, Dense, Mat};
use crate::{
	Angle, MatrixPolicy, Numerical, NumericalOperator, Routine,
	quantum::{ControlState, QuantumRegionBuilder},
	routine::link::{Import, link},
	semantic::{self, CompileLimits},
	ssa::{
		CallArgument, CallModifiers, InstructionKind, VerifiedRoutineProgram,
		storage::{Reader, Writer},
	},
	vm::{
		GateRequest, InterpreterLimits, MatrixHandler, QuantumBackend, QuantumControl, RunInputs,
		RuntimeCause,
		direct::{self, prepared::prepare_dispatch},
	},
};
use googletest::prelude::*;
use std::{collections::BTreeMap, io};

fn restore(source: &VerifiedRoutineProgram) -> Result<VerifiedRoutineProgram> {
	let limits = CompileLimits::default();
	let mut writer = Writer::buffer(limits, source.retained_bytes())?;
	writer.captures(source)?;
	let data = writer.finish();
	let mut reader = Reader::new(&data, limits)?;
	let bank = reader.captures()?;
	Ok(source
		.program()
		.clone()
		.verify_with_captures(bank, reader.finish()?)?)
}

#[derive(Debug, PartialEq, Clone)]
enum Request {
	Channel {
		key: usize,
		targets: Vec<usize>,
		tolerance: u64,
		entries: Vec<C>,
	},
	Matrix {
		key: usize,
		controls: Vec<QuantumControl>,
		targets: Vec<usize>,
		adjoint: bool,
		evidence: [u64; 3],
	},
}

#[derive(Clone)]
struct Observed<'a, const DENSITY: bool> {
	state: Dense<'a, DENSITY>,
	requests: Vec<Request>,
}

impl<const DENSITY: bool> QuantumBackend for Observed<'_, DENSITY> {
	type Error = io::Error;
	const MATRIX: Option<MatrixHandler<Self>> = Some(|backend, request| {
		backend.requests.push(Request::Matrix {
			key: request.capture,
			controls: request.controls.to_vec(),
			targets: request.targets.to_vec(),
			adjoint: request.adjoint,
			evidence: request.matrix.evidence_identity(),
		});
		Dense::<DENSITY>::MATRIX.ok_or_else(|| io::Error::other("missing matrix handler"))?(
			&mut backend.state,
			request,
		)
	});

	const CHANNEL: Option<crate::vm::ChannelHandler<Self>> = if DENSITY {
		Some(|backend, request| {
			backend.requests.push(Request::Channel {
				key: request.capture,
				targets: request.targets.to_vec(),
				tolerance: request.channel.tolerance().to_bits(),
				entries: request
					.channel
					.operators()
					.iter()
					.map(|op| op.view()[(0, 1)])
					.collect(),
			});
			Dense::<DENSITY>::CHANNEL.ok_or_else(|| io::Error::other("missing channel handler"))?(
				&mut backend.state,
				request,
			)
		})
	} else {
		None
	};
	fn apply_gate(&mut self, request: GateRequest<'_>) -> io::Result<()> {
		self.state.apply_gate(request)
	}
	fn measure(&mut self, wire: usize) -> io::Result<bool> {
		self.state.measure(wire)
	}
	fn reset(&mut self, wire: usize) -> io::Result<()> {
		self.state.reset(wire)
	}
	fn barrier(&mut self, wires: &[usize]) -> io::Result<()> {
		self.state.barrier(wires)
	}
}

// The dense comparison checks all entries to 2e-12. The only inexact
// arithmetic here is a short product of binary64 amplitudes and phases.
fn compare<const DENSITY: bool>(
	source: &VerifiedRoutineProgram,
	loaded: &VerifiedRoutineProgram,
	start: Dense<'_, DENSITY>,
	requests: &[Request],
	expected: &Mat<C>,
) -> Result<()> {
	let vm = InterpreterLimits::default();
	let inputs = RunInputs::default();
	let original = source.runnable().or_fail()?;
	let old = prepare_dispatch(original, vm)?;
	let template = Observed {
		state: start,
		requests: Vec::new(),
	};
	let mut reference = template.clone();
	let output = direct::run(original, &mut reference, &inputs, vm)?;
	verify_eq!(reference.requests.as_slice(), requests)?;
	reference.state.check(expected)?;
	let entry = loaded.runnable().or_fail()?;
	let mut stale = template.clone();
	let failure = direct::run_prepared(entry, &old, &mut stale, &inputs, vm)
		.err()
		.or_fail()?;
	verify_true!(matches!(
		failure.cause,
		RuntimeCause::InvalidVerifiedProgram(_)
	))?;
	verify_true!(stale.requests.is_empty())?;
	stale.state.check(&template.state.state)?;
	let dispatch = prepare_dispatch(entry, vm)?;
	for replay in [false, true] {
		let mut observed = template.clone();
		let actual = if replay {
			direct::run_prepared(entry, &dispatch, &mut observed, &inputs, vm)?
		} else {
			direct::run(entry, &mut observed, &inputs, vm)?
		};
		verify_eq!(actual, output)?;
		verify_eq!(observed.requests.as_slice(), requests)?;
		observed.state.check(expected)?;
	}
	Ok(())
}

#[gtest]
fn controlled_adjoint_keeps_full_phase_and_leaves_the_operator_general() -> Result<()> {
	let limits = CompileLimits::default();
	let policy = MatrixPolicy::default();
	let op = NumericalOperator::from_fn(2, policy, |row, col| match (row, col) {
		(0, 1) => C::I,
		(1, 0) => C::ONE,
		_ => C::ZERO,
	})?;
	let mut region = QuantumRegionBuilder::new(1, 0)?;
	region.numerical(op, &[region.qubit(0)?], &[])?;
	region.global_phase(Angle::radians(0.375)?, &[])?;
	let routine = Routine::<Numerical>::from_region(&region.finish()?, 0.0, policy, limits)?
		.controlled(&[ControlState::Zero, ControlState::One], limits)?;
	let source =
		super::super::import("stored", "qubit[3] q; barrier q[2],q[0],q[1];")?.into_typed();
	let base = semantic::linked(source.syntax(), limits)?;
	let mut table = base.program().clone();
	let id = table.routine_id(table.routines.len());
	let site = table
		.blocks
		.iter_mut()
		.flat_map(|b| &mut b.instructions)
		.find(|op| matches!(op.kind, InstructionKind::Barrier { .. }))
		.or_fail()?;
	site.kind = InstructionKind::Call {
		region: id,
		arguments: vec![CallArgument::Quantum; 3],
		modifiers: CallModifiers {
			adjoint: true,
			..CallModifiers::default()
		},
		memory: None,
	};
	let linked = link(
		&table,
		base.captures(),
		&[Import::new(id, &routine)],
		limits,
	)?;
	let program = linked.verified();
	let loaded = restore(program)?;
	let key = program.reachable_matrices().next().or_fail()?.0;
	let expected = Request::Matrix {
		key,
		targets: vec![2],
		controls: vec![
			QuantumControl {
				qubit: 0,
				positive: false,
			},
			QuantumControl {
				qubit: 1,
				positive: true,
			},
		],
		adjoint: true,
		evidence: [0; 3],
	};
	let oracles = BTreeMap::new();
	let payloads = BTreeMap::new();
	for basis in 0..8 {
		// On |q1 q0> = |10>, M† maps |0> to -i|1> and |1> to |0>.
		let (row, phase) = match basis {
			2 => (6, -C::I * C::cis(-0.375)),
			6 => (2, C::cis(-0.375)),
			_ => (basis, C::ONE),
		};
		let column = Mat::from_fn(8, 1, |i, _| if i == row { phase } else { C::ZERO });
		let start = Dense::<false>::from_banks(3, &oracles, &payloads, &[(basis, C::ONE)], 0);
		compare(
			program,
			&loaded,
			start,
			std::slice::from_ref(&expected),
			&column,
		)?;
	}
	Ok(())
}

fn payload(source: &str, payload: crate::QuantumPayload) -> Result<VerifiedRoutineProgram> {
	let limits = CompileLimits::default();
	let module = super::super::import("stored", source)?.into_typed();
	let mut program = semantic::linked(module.syntax(), limits)?.program().clone();
	let item = program
		.blocks
		.iter_mut()
		.flat_map(|block| &mut block.instructions)
		.find(|op| matches!(op.kind, InstructionKind::Barrier { .. }))
		.or_fail()?;
	item.kind = InstructionKind::Payload { capture: 23 };
	let captures = crate::ssa::Captures {
		quantum: BTreeMap::from([(23, payload)]).into(),
		..crate::ssa::Captures::default()
	};
	Ok(program.verify_with_captures(captures, limits)?)
}

#[gtest]
fn channel_order_multiplicity_and_off_diagonal_density_survive_loading() -> Result<()> {
	let policy = MatrixPolicy::default();
	let stay = NumericalOperator::from_fn(2, policy, |row, col| match (row, col) {
		(0, 0) => C::ONE,
		(1, 1) => C::from(0.5),
		_ => C::ZERO,
	})?;
	let jump = NumericalOperator::from_fn(2, policy, |row, col| {
		if (row, col) == (0, 1) {
			C::from(0.5)
		} else {
			C::ZERO
		}
	})?;
	let channel =
		crate::KrausChannel::new(vec![jump.clone(), stay, jump.clone(), jump], -0.0, policy)?;
	let program = payload(
		"qubit q; barrier q;",
		crate::QuantumPayload::Channel(channel),
	)?;
	let loaded = restore(&program)?;
	let oracles = BTreeMap::new();
	let payloads = BTreeMap::new();
	let h = std::f64::consts::FRAC_1_SQRT_2;
	let start = Dense::<true>::from_banks(
		1,
		&oracles,
		&payloads,
		&[(0, C::from(h)), (1, C::new(0., h))],
		0,
	);
	// Each jump takes a quarter of the excited population to |0>.
	let expected = faer::mat![
		[C::from(0.875), C::new(0.0, -0.25)],
		[C::new(0.0, 0.25), C::from(0.125)],
	];
	let request = Request::Channel {
		key: 23,
		targets: vec![0],
		tolerance: (-0.0_f64).to_bits(),
		entries: vec![C::from(0.5), C::ZERO, C::from(0.5), C::from(0.5)],
	};
	compare(&program, &loaded, start, &[request], &expected)
}

#[gtest]
fn signed_raw_controls_select_only_the_declared_sector_for_each_binding() -> Result<()> {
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
	let cases = (any::<[bool; 2]>(), any::<i8>(), any::<i8>());
	runner.run(&cases, |(signs, re, im)| {
		raw_sector(signs, C::new(f64::from(re), f64::from(im)) / 64.0)
			.map_err(|e| TestCaseError::fail(e.to_string()))
	})?;
	Ok(())
}

fn raw_sector([high, low]: [bool; 2], gain: C) -> Result<()> {
	let matrix =
		NumericalOperator::from_fn(2, MatrixPolicy::default(), |row, col| match (row, col) {
			(0, 1) => gain,
			(1, 0) => C::I,
			_ => C::ZERO,
		})?;
	let program = payload(
		"qubit[3] q; barrier q[2],q[0],q[1];",
		crate::QuantumPayload::Matrix {
			matrix,
			control_states: [high, low].into(),
		},
	)?;
	let restored = restore(&program)?;
	let oracles = BTreeMap::new();
	let payloads = BTreeMap::new();
	let h = std::f64::consts::FRAC_1_SQRT_2;
	let initial = (0..8).map(|i| (i, C::from(h / 2.0))).collect::<Vec<_>>();
	let start = Dense::<false>::from_banks(3, &oracles, &payloads, &initial, 0);
	let expected = Mat::from_fn(8, 1, |row, _| {
		let multiplier = if (row >= 4) != high || (row % 2 == 1) != low {
			C::ONE
		} else if row & 2 == 0 {
			gain
		} else {
			C::I
		};
		multiplier * (h / 2.0)
	});
	let request = Request::Matrix {
		key: 23,
		controls: vec![
			QuantumControl {
				qubit: 2,
				positive: high,
			},
			QuantumControl {
				qubit: 0,
				positive: low,
			},
		],
		targets: vec![1],
		adjoint: false,
		evidence: [0; 3],
	};
	compare(&program, &restored, start, &[request], &expected)
}
