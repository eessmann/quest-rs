//! Structured construction observed at the checked direct and prepared entry.
mod export;
use super::ProgramBuilder;
use crate::{Angle, Gate, Modifier, Numerical, QuantumRegionBuilder, Routine, Uint, Unitary};
use googletest::prelude::*;
use quest_language::{
	GateKind,
	classical::{ScalarValue, Width},
	semantic::{CompileLimits, builder::imports::GateImports as _},
	vm::{
		ClassicalValue, GateRequest, InterpreterLimits, QuantumBackend, QuantumControl, RunInputs,
		RunOutput, direct,
	},
};
use std::io;

#[derive(Debug, PartialEq)]
enum Event {
	Gate(GateKind, Vec<u64>, Vec<usize>, Vec<QuantumControl>, bool),
	Matrix(Vec<usize>, Vec<QuantumControl>, bool),
	Channel(Vec<usize>, u64),
	Reset(usize),
}
#[derive(Default)]
struct Observer(Vec<Event>);
impl QuantumBackend for Observer {
	type Error = io::Error;
	const MATRIX: Option<quest_language::vm::MatrixHandler<Self>> = Some(|backend, request| {
		backend.0.push(Event::Matrix(
			request.targets.to_vec(),
			request.controls.to_vec(),
			request.adjoint,
		));
		Ok(())
	});
	const CHANNEL: Option<quest_language::vm::ChannelHandler<Self>> = Some(|backend, request| {
		backend.0.push(Event::Channel(
			request.targets.to_vec(),
			request.channel.tolerance().to_bits(),
		));
		Ok(())
	});
	fn apply_gate(&mut self, request: GateRequest<'_>) -> io::Result<()> {
		self.0.push(Event::Gate(
			request.gate,
			request.parameters.iter().map(|v| v.to_bits()).collect(),
			request.targets.to_vec(),
			request.controls.to_vec(),
			request.inverse,
		));
		Ok(())
	}
	fn reset(&mut self, wire: usize) -> io::Result<()> {
		self.0.push(Event::Reset(wire));
		Ok(())
	}
	fn measure(&mut self, _: usize) -> io::Result<bool> {
		Err(io::Error::other("unexpected measurement"))
	}
	fn barrier(&mut self, _: &[usize]) -> io::Result<()> {
		Err(io::Error::other("unexpected barrier"))
	}
}

fn compare_runs(
	entry: direct::Runnable<'_>,
	dispatch: &direct::prepared::PreparedDispatch,
	inputs: &RunInputs,
	limits: InterpreterLimits,
) -> Result<(RunOutput, Vec<Event>)> {
	let mut plain = Observer::default();
	let mut replay = Observer::default();
	let result = direct::run(entry, &mut plain, inputs, limits)?;
	verify_eq!(
		direct::run_prepared(entry, dispatch, &mut replay, inputs, limits)?,
		result
	)?;
	verify_eq!(replay.0, plain.0)?;
	Ok((result, plain.0))
}

fn turn() -> Result<Routine<Unitary>> {
	let mut b = QuantumRegionBuilder::new(1, 0)?;
	let angle = Angle::parameter(b.parameter("angle")?)?;
	b.global_phase(angle.clone(), &[])?;
	b.gate(Gate::Rz(angle), &[b.qubit(0)?], &[])?;
	Ok(Routine::<Unitary>::from_region(
		&b.finish()?,
		CompileLimits::default(),
	)?)
}

#[gtest]
fn mixed_captures_retain_their_authority_at_the_exact_storage_limit() -> Result<()> {
	use crate::{BoundGate, LanguageError, MatrixPolicy};
	let policy = MatrixPolicy::default();
	let matrix = BoundGate::X.matrix(policy)?;
	let tolerance = 1.25e-7_f64;
	let mut source = QuantumRegionBuilder::new(1, 0)?;
	source.gate(Gate::Rx(Angle::pi(1, 4)?), &[source.qubit(0)?], &[])?;
	let region = source.finish()?.bind(&[])?;
	let handle = turn()?;
	let build = |storage_bytes| -> Result<_> {
		let mut b = ProgramBuilder::new()?;
		let a = b.qubit("a", 1)?;
		let q = [b.qubit("q", 1)?];
		let theta = b.angle(-0.0)?;
		let step = b.import_gate("step", handle.clone())?;
		b.matrix(matrix.clone(), &q, &[(a, false)])?;
		b.region(region.clone(), &q, &[])?;
		b.channel(vec![matrix.clone()], &q, tolerance, policy)?;
		b.call_gate(&step, &[theta], &q, &[])?;
		Ok(b.into_invocation(CompileLimits {
			storage_bytes,
			..CompileLimits::default()
		}))
	};
	let mut lo = 0;
	let mut hi = CompileLimits::default().storage_bytes;
	while lo < hi {
		let mid = lo.midpoint(hi);
		if build(mid)?.is_ok() {
			hi = mid;
		} else {
			lo = mid.checked_add(1).or_fail()?;
		}
	}
	let (caller, origins) = build(hi)??;
	let short = build(hi.checked_sub(1).or_fail()?)?.unwrap_err();
	let LanguageError::Semantic(error) = short else {
		return fail!("expected storage rejection, got {short}");
	};
	verify_eq!(error.kind, quest_language::semantic::ErrorKind::Resource)?;
	verify_eq!(origins.len(), 1)?;
	verify_eq!(
		origins.first().or_fail()?.snapshot_id(),
		region.snapshot_id()
	)?;
	let path = crate::PortableProvenance::unchanged(crate::OptimizerSnapshot::Structured(
		caller.verified().snapshot(),
	));
	let ledger = crate::BudgetLedger::new(crate::OptimizationLimits::default());
	let publication = caller.publication(&path)?.embedded(&origins);
	let retained = publication.admit(&ledger, 0)?;
	let active = ledger.usage();
	let short = publication.reserve_edit(&ledger, 1)?;
	verify_true!(matches!(
		publication.publish(&ledger, short, 0, 1),
		Err(crate::Error::StorageLimit)
	))?;
	verify_eq!(ledger.usage().retained_bytes, active.retained_bytes)?;
	verify_gt!(ledger.usage().work, active.work)?;
	drop(retained);
	verify_eq!(ledger.usage().retained_bytes, 0)?;
	let entry = caller.verified().runnable().or_fail()?;
	let limits = InterpreterLimits::default();
	let inputs = RunInputs::default();
	let dispatch = direct::prepared::prepare_dispatch(entry, limits)?;
	let (_, retained, _) = dispatch.matrices().next().or_fail()?;
	verify_eq!(retained.storage(), matrix.storage())?;
	let (_, channel) = dispatch.channels().next().or_fail()?;
	verify_eq!(
		channel.operators().first().or_fail()?.storage(),
		matrix.storage()
	)?;
	let (_, events) = compare_runs(entry, &dispatch, &inputs, limits)?;
	verify_eq!(
		events,
		[
			Event::Matrix(
				vec![1],
				vec![QuantumControl {
					qubit: 0,
					positive: false
				}],
				false
			),
			Event::Gate(
				GateKind::Rx,
				vec![std::f64::consts::FRAC_PI_4.to_bits()],
				vec![1],
				vec![],
				false
			),
			Event::Channel(vec![1], tolerance.to_bits()),
			Event::Gate(
				GateKind::GlobalPhase,
				vec![(-0.0_f64).to_bits()],
				vec![],
				vec![],
				false
			),
			Event::Gate(
				GateKind::Rz,
				vec![(-0.0_f64).to_bits()],
				vec![1],
				vec![],
				false
			),
		]
	)
}

fn modified_turn(numerical: bool, depth: usize, defect: u8, value: i64) -> Result<()> {
	use crate::{Int, LanguageError};
	use quest_language::semantic::ErrorKind;
	let mut b = ProgramBuilder::new()?;
	let mut gate = if numerical {
		b.import_gate("turn", Routine::<Numerical>::from(turn()?))?
	} else {
		b.import_gate("turn", turn()?)?
	};
	for _ in 0..depth {
		gate = b.define_gate("wrap", 1, 1, |body, args, wires| {
			body.call_gate(&gate, args, wires, &[])
		})?;
	}
	let target = [b.qubit("q", 1)?];
	let theta = [b.angle(0.125)?];
	let count = b.input::<Int<64>>("count")?;
	let zero = Modifier::Power(b.integer(0)?);
	let mut modifiers = vec![Modifier::Power(b.integer(2)?)];
	match defect {
		0 => {}
		1 => modifiers.extend([Modifier::Inverse, Modifier::Inverse]),
		2 => modifiers.extend([zero, Modifier::Power(b.integer(-1)?)]),
		3 => modifiers.extend([Modifier::Power(b.read(&count)?), zero]),
		_ => modifiers.push(Modifier::Power(b.read(&count)?)),
	}
	b.call_gate(&gate, &theta, &target, &modifiers)?;
	let publication = b.into_invocation(CompileLimits::default());
	if numerical && defect != 0 {
		let Err(LanguageError::Semantic(error)) = publication else {
			return fail!(
				"a numerical call requires a nonnegative count and cannot claim an inverse"
			);
		};
		return verify_eq!(error.kind, ErrorKind::Capability);
	}
	let (caller, _) = publication?;
	let entry = caller.verified().runnable().or_fail()?;
	let limits = InterpreterLimits::default();
	let mut inputs = RunInputs::default();
	let value = i128::from(value);
	inputs.insert(
		"count",
		ClassicalValue::Scalar(ScalarValue::signed(Width::new(64)?, value)?),
	)?;
	let dispatch = direct::prepared::prepare_dispatch(entry, limits)?;
	let (_, events) = compare_runs(entry, &dispatch, &inputs, limits)?;
	let count = match defect {
		0 | 1 => 2,
		2 | 3 => 0,
		_ => value.checked_mul(2).or_fail()?,
	};
	let mut expected = Vec::new();
	for _ in 0..count.unsigned_abs() {
		let phase = Event::Gate(
			GateKind::GlobalPhase,
			vec![0.125_f64.to_bits()],
			vec![],
			vec![],
			count < 0,
		);
		let turn = Event::Gate(
			GateKind::Rz,
			vec![0.125_f64.to_bits()],
			vec![0],
			vec![],
			count < 0,
		);
		expected.extend(if count < 0 {
			[turn, phase]
		} else {
			[phase, turn]
		});
	}
	verify_eq!(events, expected)
}

#[gtest]
fn numerical_restrictions_precede_modifier_simplification_through_wrappers() -> Result<()> {
	use proptest::test_runner::{Config, RngAlgorithm, TestCaseError, TestRng, TestRunner};
	for defect in 0..=4 {
		modified_turn(true, 2, defect, 2)?;
		modified_turn(false, 2, defect, -3)?;
	}
	let mut runner = TestRunner::new_with_rng(
		Config {
			cases: 32,
			failure_persistence: None,
			..Config::default()
		},
		TestRng::deterministic_rng(RngAlgorithm::ChaCha),
	);
	runner.run(
		&(0usize..=4, 0u8..=4, -4i64..=4),
		|(depth, defect, value)| {
			for numerical in [true, false] {
				modified_turn(numerical, depth, defect, value)
					.map_err(|error| TestCaseError::fail(error.to_string()))?;
			}
			Ok(())
		},
	)?;
	Ok(())
}

#[gtest]
fn numerical_wrapper_uses_the_current_count_and_each_sites_phase() -> Result<()> {
	use crate::{BoundGate, MatrixPolicy};
	let policy = MatrixPolicy::default();
	let mut region = QuantumRegionBuilder::new(1, 0)?;
	let theta = Angle::parameter(region.parameter("theta")?)?;
	region.global_phase(theta, &[])?;
	region.numerical(BoundGate::S.matrix(policy)?, &[region.qubit(0)?], &[])?;
	let routine = Routine::<Numerical>::from_region(
		&region.finish()?,
		0.0,
		policy,
		CompileLimits::default(),
	)?;
	let mut b = ProgramBuilder::new()?;
	let step = b.import_gate("step", routine)?;
	let wrap = b.define_gate("wrap", 1, 1, |body, args, q| {
		body.call_gate(&step, args, q, &[])
	})?;
	let count = b.input::<Uint<64>>("count")?;
	let wires = [b.qubit("a", 1)?, b.qubit("b", 1)?];
	let first = b.angle(-0.0)?;
	b.call_gate(&wrap, &[first], &wires[..1], &[])?;
	let second = b.angle(Angle::pi(1, 4)?)?;
	let modifiers = [
		Modifier::UnsignedPower(b.read(&count)?),
		Modifier::Control {
			positive: false,
			count: 1,
		},
		Modifier::Adjoint,
	];
	b.call_gate(&wrap, &[second], &wires, &modifiers)?;
	let (caller, _) = b.into_invocation(CompileLimits::default())?;
	let entry = caller.verified().runnable().or_fail()?;
	let limits = InterpreterLimits::default();
	let dispatch = direct::prepared::prepare_dispatch(entry, limits)?;
	for n in [2, 0, 1] {
		let mut inputs = RunInputs::default();
		inputs.insert(
			"count",
			ClassicalValue::Scalar(ScalarValue::unsigned(Width::new(64)?, n)?),
		)?;
		let minus_zero = vec![(-0.0_f64).to_bits()];
		let mut expected = vec![
			Event::Gate(GateKind::GlobalPhase, minus_zero, vec![], vec![], false),
			Event::Matrix(vec![0], vec![], false),
		];
		for _ in 0..n {
			let theta = vec![std::f64::consts::FRAC_PI_4.to_bits()];
			let signs = vec![QuantumControl {
				qubit: 0,
				positive: false,
			}];
			expected.push(Event::Matrix(vec![1], signs.clone(), true));
			expected.push(Event::Gate(
				GateKind::GlobalPhase,
				theta,
				vec![],
				signs,
				true,
			));
		}
		let (_, events) = compare_runs(entry, &dispatch, &inputs, limits)?;
		verify_eq!(events, expected)?;
	}
	Ok(())
}

#[gtest]
fn imported_procedures_share_writes_and_return_the_last_result() -> Result<()> {
	use crate::{Effectful, Int, QubitParameter, RankedArrayRef};
	use quest_language::semantic::{ErrorKind, builder::imports::ProcedureImports as _};
	let shape = [1, 2];
	let mutable = RankedArrayRef::<Int<64>, 2>::mutable(shape);
	let mut library = ProgramBuilder::new()?;
	library.define_subroutine("advance", mutable.clone(), |b, values| {
		let index = [b.integer::<64>(0)?, b.integer(1)?];
		let next = b.ranked_read(&values, &index)?.add(&b.integer(2)?)?;
		b.ranked_write(&values, &index, &next)?;
		b.ranked_read(&values, &index)
	})?;
	library.define_array_subroutine("increment_first", mutable.clone(), shape, |b, values| {
		let index = [b.integer::<64>(0)?, b.integer(0)?];
		let next = b.ranked_read(&values, &index)?.add(&b.integer(1)?)?;
		b.ranked_write(&values, &index, &next)?;
		Ok(values)
	})?;
	library.define_procedure("clear", QubitParameter, |b, q| b.reset(&q))?;
	let (library, _) = library.into_invocation(CompileLimits::default())?;
	let handle = |name: &str| -> Result<_> {
		let program = library.verified().program();
		let row = program
			.routines
			.iter()
			.find(|r| r.name.starts_with(name))
			.or_fail()?;
		Ok(library.original().routine::<Effectful>(row.id)?)
	};
	let mut b = ProgramBuilder::new()?;
	let advance = handle("advance")?.repeat(3)?;
	let readonly = RankedArrayRef::<Int<64>, 2>::readonly(shape);
	let bad = b.import_subroutine::<_, Int<64>>("bad", readonly, advance.clone());
	verify_eq!(bad.err().or_fail()?.kind, ErrorKind::Type)?;
	let step = b.import_subroutine::<_, Int<64>>("step", mutable.clone(), advance)?;
	let update = b.import_array_subroutine::<_, Int<64>, 2>(
		"update",
		mutable,
		shape,
		handle("increment_first")?.repeat(2)?,
	)?;
	let clear = b.import_procedure("clear", QubitParameter, handle("clear")?.repeat(2)?)?;
	let skip = b.import_procedure("skip", QubitParameter, handle("clear")?.repeat(0)?)?;
	let q = b.qubit("q", 1)?;
	let initial = [b.integer::<64>(0)?, b.integer(1)?];
	let values = b.ranked_array("values", shape, &initial)?;
	let last = b.call_subroutine(&step, values.clone())?;
	b.output("last", &last)?;
	let updated = b.call_array_subroutine(&update, values.clone())?;
	b.output_array("result", &updated)?;
	b.output_array("after", &values)?;
	b.call_procedure(&skip, q.clone())?;
	b.call_procedure(&clear, q)?;
	let (caller, _) = b.into_invocation(CompileLimits::default())?;
	let entry = caller.verified().runnable().or_fail()?;
	let limits = InterpreterLimits::default();
	let inputs = RunInputs::default();
	let dispatch = direct::prepared::prepare_dispatch(entry, limits)?;
	let (result, events) = compare_runs(entry, &dispatch, &inputs, limits)?;
	let int = |v| -> Result<_> {
		Ok(ClassicalValue::Scalar(ScalarValue::signed(
			Width::new(64)?,
			v,
		)?))
	};
	let row = ClassicalValue::Array(vec![ClassicalValue::Array(vec![int(2)?, int(7)?])]);
	verify_eq!(result.outputs.get("last"), Some(&int(7)?))?;
	verify_eq!(result.outputs.get("result"), Some(&row))?;
	verify_eq!(result.outputs.get("after"), Some(&row))?;
	verify_eq!(events, [Event::Reset(0), Event::Reset(0)])
}
