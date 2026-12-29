//! Finite appends observed at the checked caller and execution boundaries.
use super::{Builder, CaptureBank, FiniteOperation as F};
use crate::semantic::builder::imports::{GateImports as _, ProcedureImports as _};
use crate::{
	Angle, GateKind, MatrixPolicy, NumericalOperator,
	classical::{FloatWidth, ScalarValue},
	quantum::{Control, ControlState, Gate, QuantumRegionBuilder},
	vm::{ChannelHandler, ClassicalValue, MatrixHandler, QuantumControl},
};
use crate::{
	semantic::{CompileLimits, ErrorKind},
	ssa::Captures,
	vm::{GateRequest, InterpreterLimits, QuantumBackend, RunInputs, direct},
};
use googletest::prelude::*;

#[derive(Default)]
struct Observer {
	events: Vec<Event>,
	outcome: bool,
}

#[derive(Debug, PartialEq)]
enum Event {
	Reset(usize),
	Measure(usize),
	Barrier(Vec<usize>),
	Gate(GateKind, Vec<u64>, Vec<usize>, Vec<QuantumControl>, bool),
	Matrix(Vec<usize>, Vec<QuantumControl>, bool, bool),
	Channel(Vec<usize>, u64),
}

impl QuantumBackend for Observer {
	type Error = std::io::Error;
	const MATRIX: Option<MatrixHandler<Self>> = Some(|obs, request| {
		obs.events.push(Event::Matrix(
			request.targets.to_vec(),
			request.controls.to_vec(),
			request.adjoint,
			request.matrix.is_diagonal(),
		));
		Ok(())
	});
	const CHANNEL: Option<ChannelHandler<Self>> = Some(|obs, request| {
		obs.events.push(Event::Channel(
			request.targets.to_vec(),
			request.channel.tolerance().to_bits(),
		));
		Ok(())
	});
	fn apply_gate(&mut self, gate: GateRequest<'_>) -> std::io::Result<()> {
		self.events.push(Event::Gate(
			gate.gate,
			gate.parameters.iter().map(|v| v.to_bits()).collect(),
			gate.targets.to_vec(),
			gate.controls.to_vec(),
			gate.inverse,
		));
		Ok(())
	}
	fn measure(&mut self, wire: usize) -> std::io::Result<bool> {
		self.events.push(Event::Measure(wire));
		Ok(self.outcome)
	}
	fn barrier(&mut self, wires: &[usize]) -> std::io::Result<()> {
		self.events.push(Event::Barrier(wires.to_vec()));
		Ok(())
	}
	fn reset(&mut self, wire: usize) -> std::io::Result<()> {
		self.events.push(Event::Reset(wire));
		Ok(())
	}
}

#[gtest]
fn oversized_fragment_leaves_the_caller_ready_for_an_exact_fit() -> Result<()> {
	let mut b = Builder::with_limits(CompileLimits {
		nodes: 1,
		..CompileLimits::default()
	})?;
	let q = [b.qubit("q", 1)?];
	let rejected = b.append_finite_fragment(vec![F::Reset(0), F::Reset(0)], &q, &[]);
	verify_eq!(rejected.err().or_fail()?.kind, ErrorKind::Resource)?;
	b.append_finite_fragment(vec![F::Reset(0)], &q, &[])?;
	let (_, caller) = b.finish_structured(&Captures::default(), &[], CompileLimits::default())?;
	let mut requests = Observer::default();
	direct::run(
		caller.verified().runnable().or_fail()?,
		&mut requests,
		&RunInputs::default(),
		InterpreterLimits::default(),
	)?;
	verify_eq!(requests.events, vec![Event::Reset(0)])
}

fn control(qubit: usize, positive: bool) -> QuantumControl {
	QuantumControl { qubit, positive }
}

#[gtest]
fn rejected_append_then_feedback_preserves_angles_controls_and_channel_tolerance() -> Result<()> {
	let mut finite = QuantumRegionBuilder::new(3, 1)?;
	let a = finite.qubit(0)?;
	let b = finite.qubit(1)?;
	let c = finite.qubit(2)?;
	let bit = finite.bit(0)?;
	let matrix =
		NumericalOperator::from_fn(2, MatrixPolicy::default(), |i, j| f64::from(i == j).into())?;
	finite.global_phase(Angle::pi(1, 4)?, &[])?;
	finite.numerical(
		matrix.clone(),
		&[b],
		&[
			Control::new(a, ControlState::Zero),
			Control::new(c, ControlState::One),
		],
	)?;
	finite.barrier(&[a, b, c])?;
	finite.measure(b, bit)?;
	finite.gate_if(bit, true, Gate::Rz(Angle::radians(-0.0)?), &[c], &[])?;
	finite.channel(vec![matrix], &[b], 1.25e-7)?;
	finite.reset(b)?;
	let bound = finite.finish()?.bind(&[])?;
	let mut caller = Builder::new()?;
	let q0 = caller.qubit("zero", 1)?;
	let q1 = caller.qubit("one", 1)?;
	let q2 = caller.qubit("two", 1)?;
	let wires = [q2, q0, q1];
	let bit = caller.output("measured", &caller.bitstring::<1>("0")?)?;
	let mut other = Builder::new()?;
	let wrong = other.local("other", &other.bitstring::<1>("0")?)?;
	let mut values = CaptureBank::default();
	values
		.scalars
		.push(ScalarValue::floating(FloatWidth::F64, 0.125)?);
	caller.gate(GateKind::Rx, &[caller.capture(0)?], &wires[..1])?;
	let error = caller
		.append_instructions(&mut values, bound.instructions(), &wires, &[wrong])
		.err()
		.or_fail()?;
	verify_eq!(error.kind, ErrorKind::InvalidIr)?;
	caller.append_instructions(&mut values, bound.instructions(), &wires, &[bit])?;
	let captures = Captures {
		scalars: values.scalars.into(),
		exact: values.exact.into(),
		quantum: values.quantum.into(),
	};
	let (_, linked) = caller.finish_structured(&captures, &[], CompileLimits::default())?;
	let checked = linked.verified();
	verify_eq!(checked.captures().scalars.len(), 3)?;
	verify_eq!(checked.captures().quantum.len(), 2)?;
	verify_eq!(checked.captures().exact.len(), 1)?;
	verify_eq!(
		checked
			.captures()
			.exact
			.get(&1)
			.or_fail()?
			.rational_pi_identity(),
		Angle::pi(1, 4)?.rational_pi_identity()
	)?;
	for outcome in [false, true] {
		let mut observer = Observer {
			outcome,
			..Observer::default()
		};
		let out = direct::run(
			checked.runnable().or_fail()?,
			&mut observer,
			&RunInputs::default(),
			InterpreterLimits::default(),
		)?;
		let mut events = vec![
			Event::Gate(
				GateKind::Rx,
				vec![0.125f64.to_bits()],
				vec![2],
				vec![],
				false,
			),
			Event::Gate(
				GateKind::GlobalPhase,
				vec![std::f64::consts::FRAC_PI_4.to_bits()],
				vec![],
				vec![],
				false,
			),
			Event::Matrix(
				vec![0],
				vec![control(2, false), control(1, true)],
				false,
				true,
			),
			Event::Barrier(vec![2, 0, 1]),
			Event::Measure(0),
		];
		if outcome {
			events.push(Event::Gate(
				GateKind::Rz,
				vec![(-0.0f64).to_bits()],
				vec![1],
				vec![],
				false,
			));
		}
		events.extend([
			Event::Channel(vec![0], 1.25e-7f64.to_bits()),
			Event::Reset(0),
		]);
		verify_eq!(observer.events, events)?;
		let expected = ScalarValue::bitstring(if outcome { "1" } else { "0" })?;
		verify_eq!(
			out.outputs.get("measured"),
			Some(&ClassicalValue::Scalar(expected))
		)?;
	}
	Ok(())
}

use super::import::Append;
use crate::{
	Routine, Unitary,
	quantum::{ProgramLimits, program::Records},
	routine::finite::call::{BoundInvocation, Definition, Invocation},
};

fn bind_call(
	source: &mut Records<Definition, Invocation>,
	child: &Routine<Unitary>,
	theta: Angle,
	adjoint: bool,
	count: usize,
) -> Result<BoundInvocation> {
	let limits = CompileLimits::default();
	let view = if adjoint {
		child.adjoint()
	} else {
		child.clone()
	};
	let view = view
		.controlled(&[ControlState::One], limits)?
		.repeat(count)?;
	let id = source.define(if adjoint { "reverse" } else { "forward" }, view)?;
	let site = source.call(
		id,
		&[source.qubit(1)?, source.qubit(0)?],
		&[theta],
		&[Control::new(source.qubit(2)?, ControlState::Zero)],
	)?;
	Ok(source.invocation(site)?.bind(&mut source.bindings(&[])?)?)
}

fn rotation() -> Result<Routine<Unitary>> {
	let mut child = QuantumRegionBuilder::new(1, 0)?;
	let theta = Angle::parameter(child.parameter("theta")?)?;
	child.global_phase(theta.clone(), &[])?;
	child.gate(Gate::Rz(theta), &[child.qubit(0)?], &[])?;
	Ok(Routine::<Unitary>::from_region(
		&child.finish()?,
		CompileLimits::default(),
	)?)
}

fn link(builder: Builder, values: CaptureBank) -> Result<crate::routine::link::Linked> {
	let captures = Captures {
		scalars: values.scalars.into(),
		exact: values.exact.into(),
		quantum: values.quantum.into(),
	};
	Ok(builder
		.finish_structured(&captures, &[], CompileLimits::default())?
		.1)
}

#[gtest]
fn ordinary_and_conditional_calls_keep_each_binding_and_share_the_checked_child() -> Result<()> {
	use crate::semantic::builder::{Float, QubitParameter, ValueParameter};
	let mut source = Records::with_limits(3, 1, ProgramLimits::default())?;
	let child = rotation()?;
	let first = bind_call(&mut source, &child, Angle::radians(-0.0)?, false, 1)?;
	let second = bind_call(&mut source, &child, Angle::pi(1, 4)?, true, 2)?;
	let mut b = Builder::new()?;
	let qs = [b.qubit("a", 1)?, b.qubit("b", 1)?, b.qubit("c", 1)?];
	let bit = [b.output("last", &b.bitstring::<1>("0")?)?];
	let mut values = CaptureBank::default();
	let signature = (ValueParameter::<Float<64>>::new(), QubitParameter);
	let procedure = b.import_procedure("procedure", signature, child.clone().into())?;
	let mut append = Append::new(&mut b, &mut values);
	let ordinary = append.call(source.owner(), &first)?;
	let conditional = F::Conditional {
		bit: 0,
		expected: true,
		operation: Box::new(append.call(source.owner(), &second)?),
	};
	append.commit(
		vec![ordinary, F::Measure { qubit: 0, bit: 0 }, conditional],
		&qs,
		&bit,
	)?;
	let gate = b.import_gate("same", child)?;
	b.call_gate(&gate, &[b.floating::<64>(0.5)?], &qs[..1], &[])?;
	b.call_procedure(&procedure, (b.floating::<64>(0.25)?, qs[2].clone()))?;
	let linked = link(b, values)?;
	let mut observer = Observer {
		outcome: true,
		..Observer::default()
	};
	direct::run(
		linked.verified().runnable().or_fail()?,
		&mut observer,
		&RunInputs::default(),
		InterpreterLimits::default(),
	)?;
	let signs = vec![control(2, false), control(0, true)];
	let angle = std::f64::consts::FRAC_PI_4;
	let rotation = |value: f64, q, signs, adjoint| {
		Event::Gate(GateKind::Rz, vec![value.to_bits()], vec![q], signs, adjoint)
	};
	let phase = |value: f64, signs, adjoint| {
		Event::Gate(
			GateKind::GlobalPhase,
			vec![value.to_bits()],
			vec![],
			signs,
			adjoint,
		)
	};
	verify_eq!(
		observer.events,
		vec![
			phase(-0.0, signs.clone(), false),
			rotation(-0.0, 1, signs.clone(), false),
			Event::Measure(0),
			rotation(angle, 1, signs.clone(), true),
			phase(angle, signs.clone(), true),
			rotation(angle, 1, signs.clone(), true),
			phase(angle, signs, true),
			phase(0.5, vec![], false),
			rotation(0.5, 0, vec![], false),
			phase(0.25, vec![], false),
			rotation(0.25, 2, vec![], false)
		]
	)?;
	let ids = linked.declarations();
	let finite = linked.routine::<Unitary>(*ids.get(1).or_fail()?)?;
	let explicit = linked.routine::<Unitary>(*ids.last().or_fail()?)?;
	verify_true!(finite.same_entry(&explicit))
}

#[gtest]
fn one_byte_short_rejects_the_whole_append_including_its_declaration() -> Result<()> {
	let mut source = Records::with_limits(3, 0, ProgramLimits::default())?;
	let call = bind_call(&mut source, &rotation()?, Angle::pi(1, 4)?, false, 1)?;
	let mut simple = QuantumRegionBuilder::new(3, 0)?;
	simple.reset(simple.qubit(0)?)?;
	let simple = simple.finish()?.bind(&[])?;
	let attempt = |bytes, twice| -> Result<_> {
		let mut caller = Builder::with_limits(CompileLimits {
			storage_bytes: bytes,
			..CompileLimits::default()
		})?;
		let mut bank = CaptureBank::default();
		let wires = [
			caller.qubit("a", 1)?,
			caller.qubit("b", 1)?,
			caller.qubit("c", 1)?,
		];
		let mut append = Append::new(&mut caller, &mut bank);
		let operation = append.call(source.owner(), &call);
		let result = operation.and_then(|operation| {
			let mut body = vec![operation];
			if twice {
				body.push(append.call(source.owner(), &call)?);
			}
			append.commit(body, &wires, &[])
		});
		Ok((caller, bank, wires, result))
	};
	let mut high = CompileLimits::default().storage_bytes;
	let mut low = 0usize;
	attempt(high, false)?.3?;
	verify_eq!(
		attempt(low, false)?.3.err().or_fail()?.kind,
		ErrorKind::Resource
	)?;
	while high.abs_diff(low) > 1 {
		let midpoint = high.midpoint(low);
		if attempt(midpoint, false)?.3.is_ok() {
			high = midpoint;
		} else {
			low = midpoint;
		}
	}
	let (caller, bank, _, ok) = attempt(high, false)?;
	ok?;
	let full = link(caller, bank)?;
	verify_eq!(
		attempt(high, true)?.3.err().or_fail()?.kind,
		ErrorKind::Resource
	)?;
	verify_eq!(full.verified().captures().scalars.len(), 1)?;
	let (mut caller, mut bank, wires, error) = attempt(low, false)?;
	verify_eq!(error.err().or_fail()?.kind, ErrorKind::Resource)?;
	caller.append_instructions(&mut bank, simple.instructions(), &wires, &[])?;
	let recovered = link(caller, bank)?;
	verify_true!(recovered.verified().captures().scalars.is_empty())?;
	verify_true!(recovered.declarations().is_empty())?;
	let mut requests = Observer::default();
	direct::run(
		recovered.verified().runnable().or_fail()?,
		&mut requests,
		&RunInputs::default(),
		InterpreterLimits::default(),
	)?;
	verify_eq!(requests.events, vec![Event::Reset(0)])
}

// Each edited schedule changes just one source identity or coefficient.
fn check_corruption(target: usize, positive: bool, defect: u8) -> Result<()> {
	use crate::{BoundAngleTarget, quantum::Operation, rational::RBig};
	let mut finite = QuantumRegionBuilder::new(2, 1)?;
	let q = finite.qubit(target)?;
	let c = finite.qubit(1 ^ target)?;
	let angle = Angle::affine(RBig::from(1), RBig::from(1))?;
	finite.gate_if(
		finite.bit(0)?,
		false,
		Gate::Rz(angle.clone()),
		&[q],
		&[Control::new(
			c,
			if positive {
				ControlState::One
			} else {
				ControlState::Zero
			},
		)],
	)?;
	let original = finite.finish()?.bind(&[])?;
	let other = QuantumRegionBuilder::new(2, 1)?;
	let mut bad = original.instructions().to_vec();
	let instruction = bad.first_mut().or_fail()?;
	let Operation::Conditional { bit, operation, .. } = &mut instruction.operation else {
		return fail!("expected conditional");
	};
	match defect {
		0 => *bit = other.bit(0)?,
		1 => {
			let Operation::Gate { targets, .. } = operation.as_mut() else {
				return fail!("expected rotation");
			};
			*targets = vec![other.qubit(target)?].into();
		}
		_ => {
			let mut actual = instruction.angle_targets().to_vec();
			let Some(BoundAngleTarget::AffinePi { pi_denominator, .. }) =
				actual.first_mut().or_fail()?
			else {
				return fail!("expected affine angle");
			};
			*pi_denominator = 0.into();
			instruction.angle_targets = actual.into();
		}
	}
	let mut caller = Builder::new()?;
	let mut bank = CaptureBank::default();
	let wires = [caller.qubit("a", 1)?, caller.qubit("b", 1)?];
	let bits = [caller.local("c", &caller.bitstring::<1>("0")?)?];
	let failure = caller
		.append_instructions(&mut bank, &bad, &wires, &bits)
		.err()
		.or_fail()?;
	verify_eq!(failure.kind, ErrorKind::InvalidIr)?;
	caller.append_instructions(&mut bank, original.instructions(), &wires, &bits)?;
	let linked = link(caller, bank)?;
	let caller = linked.verified();
	verify_eq!(caller.captures().exact.get(&0), Some(&angle))?;
	let mut observer = Observer::default();
	direct::run(
		caller.runnable().or_fail()?,
		&mut observer,
		&RunInputs::default(),
		InterpreterLimits::default(),
	)?;
	verify_eq!(
		observer.events,
		vec![Event::Gate(
			GateKind::Rz,
			vec![(1.0 + std::f64::consts::PI).to_bits()],
			vec![target],
			vec![control(1 ^ target, positive)],
			false
		)]
	)
}

#[gtest]
fn a_corrupt_operand_or_coefficient_cannot_replace_a_local_capture() -> Result<()> {
	for target in 0..2 {
		for positive in [false, true] {
			for defect in 0..3 {
				check_corruption(target, positive, defect)?;
			}
		}
	}
	Ok(())
}

#[gtest]
fn zero_count_checks_bounds_before_alias_only_on_the_selected_path() -> Result<()> {
	use crate::{
		classical::{ValueError, Width},
		semantic::builder::Int,
		vm::RuntimeCause,
	};
	let mut b = Builder::new()?;
	let i = b.input::<Int<64>>("i")?;
	let j = b.input::<Int<64>>("j")?;
	let reg = b.qubit("q", 3)?;
	let measure = b.qubit("flag", 1)?;
	let bit = b.output("last", &b.bitstring::<1>("0")?)?;
	b.measure(&measure, &bit)?;
	let wires = [
		b.index(&reg, &b.read(&i)?)?,
		b.index(&reg, &b.read(&j)?)?,
		b.index(&reg, &b.integer::<64>(0)?)?,
	];
	let mut source = Records::with_limits(3, 1, ProgramLimits::default())?;
	let call = bind_call(&mut source, &rotation()?, Angle::pi(1, 4)?, true, 0)?;
	let mut values = CaptureBank::default();
	let mut append = Append::new(&mut b, &mut values);
	let conditional = F::Conditional {
		bit: 0,
		expected: true,
		operation: Box::new(append.call(source.owner(), &call)?),
	};
	append.commit(vec![conditional], &wires, &[bit])?;
	let linked = link(b, values)?;
	let runnable = linked.verified().runnable().or_fail()?;
	let limits = InterpreterLimits::default();
	let dispatch = direct::prepared::prepare_dispatch(runnable, limits)?;
	for (i, j) in [(0, 3), (0, 2), (1, 2)] {
		let mut inputs = RunInputs::default();
		for (name, value) in [("i", i), ("j", j)] {
			inputs.insert(
				name,
				ClassicalValue::Scalar(ScalarValue::signed(Width::new(64)?, value)?),
			)?;
		}
		for outcome in [false, true] {
			let mut obs = Observer {
				outcome,
				..Observer::default()
			};
			let result = direct::run_prepared(runnable, &dispatch, &mut obs, &inputs, limits);
			if !outcome || i != 0 {
				result?;
			} else if j == 3 {
				verify_true!(matches!(
					result.err().or_fail()?.cause,
					RuntimeCause::Value(ValueError::Index {
						index: 3,
						length: 3
					})
				))?;
			} else {
				verify_true!(matches!(result.err().or_fail()?.cause, RuntimeCause::Alias))?;
			}
			verify_eq!(obs.events, vec![Event::Measure(3)])?;
		}
	}
	Ok(())
}

fn linked_rotation(
	child: &Routine<Unitary>,
	value: f64,
	adjoint: bool,
	count: usize,
) -> Result<crate::routine::link::Linked> {
	let mut source = Records::with_limits(3, 0, ProgramLimits::default())?;
	let call = bind_call(&mut source, child, Angle::radians(value)?, adjoint, count)?;
	linked_call(source.owner(), &[call])
}

fn linked_call(owner: u64, calls: &[BoundInvocation]) -> Result<crate::routine::link::Linked> {
	let mut b = Builder::new()?;
	let wires = [b.qubit("a", 1)?, b.qubit("b", 1)?, b.qubit("c", 1)?];
	let mut values = CaptureBank::default();
	let mut append = Append::new(&mut b, &mut values);
	let operations = calls
		.iter()
		.map(|call| append.call(owner, call))
		.collect::<std::result::Result<Vec<_>, _>>()?;
	append.commit(operations, &wires, &[])?;
	link(b, values)
}

#[gtest]
fn exact_dispatch_refuses_before_traversing_an_unfunded_expression() -> Result<()> {
	let linked = linked_rotation(&rotation()?, -0.0, false, 2)?;
	let run = linked.verified().runnable().or_fail()?;
	let limits = InterpreterLimits::default();
	for storage_bytes in [0, 1, 8192] {
		let mut result = None;
		let allocation = allocation_counter::measure(|| {
			result = Some(direct::prepared::prepare_dispatch(
				run,
				InterpreterLimits {
					storage_bytes,
					..limits
				},
			));
		});
		let error = result.or_fail()?.err().or_fail()?;
		verify_true!(matches!(error.cause, crate::vm::RuntimeCause::StorageLimit))?;
		verify_eq!(allocation.count_total, 0)?;
	}
	let dispatch = direct::prepared::prepare_dispatch(run, limits)?;
	let mut observer = Observer::default();
	direct::run_prepared(run, &dispatch, &mut observer, &RunInputs::default(), limits)?;
	verify_eq!(observer.events.len(), 4)
}

#[derive(Default)]
struct Rotations {
	applied: usize,
	radians: f64,
}

impl QuantumBackend for Rotations {
	type Error = std::io::Error;

	fn apply_gate(&mut self, gate: GateRequest<'_>) -> std::io::Result<()> {
		let (GateKind::Rz, [angle]) = (gate.gate, gate.parameters) else {
			return Err(std::io::Error::other("unexpected rotation"));
		};
		self.radians = *angle;
		self.applied = self.applied.saturating_add(1);
		Ok(())
	}

	fn measure(&mut self, _: usize) -> std::io::Result<bool> {
		Err(std::io::Error::other("unexpected measurement"))
	}
	fn reset(&mut self, _: usize) -> std::io::Result<()> {
		Err(std::io::Error::other("unexpected reset"))
	}
	fn barrier(&mut self, _: &[usize]) -> std::io::Result<()> {
		Err(std::io::Error::other("unexpected barrier"))
	}
}

#[gtest]
fn affine_calls_charge_the_temporary_peak_once_and_preserve_rounding() -> Result<()> {
	let mut child = QuantumRegionBuilder::new(1, 0)?;
	let theta = Angle::parameter(child.parameter("theta")?)?;
	let angle = theta
		.scaled_ratio(2.into(), 3.into())?
		.added(&Angle::pi(1, 7)?)?;
	child.gate(Gate::Rz(angle), &[child.qubit(0)?], &[])?;
	let routine = Routine::<Unitary>::from_region(&child.finish()?, CompileLimits::default())?;
	let defaults = InterpreterLimits::default();
	let inputs = RunInputs::default();
	let mut budget = None;
	for (count, value, expected) in [
		(1, 0_i32, 0x3fdc_b91f_3bbb_a140_u64),
		(32, 3, 0x4003_9723_e777_7428_u64),
	] {
		let mut source = Records::with_limits(3, 0, ProgramLimits::default())?;
		let argument = Angle::affine(value.into(), 0.into())?;
		let call = bind_call(&mut source, &routine, argument, false, count)?;
		let linked = linked_call(source.owner(), &[call])?;
		let run = linked.verified().runnable().or_fail()?;
		let bytes = direct::runtime_storage(run, defaults.call_frames).or_fail()?;
		verify_eq!(*budget.get_or_insert(bytes), bytes)?;
		let dispatch = direct::prepared::prepare_dispatch(run, defaults)?;
		let mut rotations = Rotations::default();
		let short = InterpreterLimits {
			storage_bytes: bytes.checked_sub(1).or_fail()?,
			..defaults
		};
		let error = direct::run_prepared(run, &dispatch, &mut rotations, &inputs, short)
			.err()
			.or_fail()?;
		verify_true!(matches!(error.cause, crate::vm::RuntimeCause::StorageLimit))?;
		verify_eq!(rotations.applied, 0)?;
		verify_true!(matches!(
			dispatch
				.close(short, usize::MAX, Rotations::MATRIX, |_| {})
				.err()
				.or_fail()?
				.cause,
			crate::vm::RuntimeCause::StorageLimit
		))?;
		let limits = InterpreterLimits {
			storage_bytes: bytes,
			..defaults
		};
		let mut closed = dispatch.close(limits, usize::MAX, Rotations::MATRIX, |_| {})?;
		for pass in 0..2 {
			let mut backend = Rotations::default();
			let mut result = None;
			let allocation =
				allocation_counter::measure(|| result = Some(closed.replay(&mut backend)));
			result.or_fail()??;
			verify_eq!(backend.applied, count)?;
			verify_eq!(backend.radians.to_bits(), expected)?;
			verify_le!(usize::try_from(allocation.bytes_max)?, bytes)?;
			verify_eq!(allocation.bytes_current, 0)?;
			eprintln!("closed affine {count} replay {pass}, interpreter {bytes}, {allocation:?}");
		}
		for prepared in [false, true, true] {
			let mut backend = Rotations::default();
			let mut result = None;
			let limits = InterpreterLimits {
				storage_bytes: bytes,
				..defaults
			};
			let allocation = allocation_counter::measure(|| {
				result = Some(if prepared {
					direct::run_prepared(run, &dispatch, &mut backend, &inputs, limits)
				} else {
					direct::run(run, &mut backend, &inputs, limits)
				});
			});
			result.or_fail()??;
			verify_eq!(backend.applied, count)?;
			// Independent binary64 roundings of pi/7 and 2+pi/7,
			// computed from 70 decimal digits before conversion.
			verify_eq!(backend.radians.to_bits(), expected)?;
			verify_le!(usize::try_from(allocation.bytes_max)?, bytes)?;
			verify_eq!(allocation.bytes_current, 0)?;
			eprintln!("affine {count}, prepared {prepared}, allowance {bytes}, {allocation:?}");
		}
	}
	Ok(())
}

#[gtest]
fn maximum_repeat_is_admitted_without_expansion_and_fails_before_effects() -> Result<()> {
	let linked = linked_rotation(&rotation()?, 0.0, true, usize::MAX)?;
	let runnable = linked.verified().runnable().or_fail()?;
	let limits = InterpreterLimits {
		steps: 100,
		..InterpreterLimits::default()
	};
	let dispatch = direct::prepared::prepare_dispatch(runnable, limits)?;
	let mut obs = Observer::default();
	let error = direct::run_prepared(runnable, &dispatch, &mut obs, &RunInputs::default(), limits)
		.err()
		.or_fail()?;
	verify_true!(matches!(error.cause, crate::vm::RuntimeCause::StepLimit))?;
	verify_that!(obs.events, is_empty())
}

fn check_nested(child: &Routine<Unitary>, value: f64, adjoint: bool, count: usize) -> Result<()> {
	let linked = linked_rotation(child, value, adjoint, count)?;
	let runnable = linked.verified().runnable().or_fail()?;
	let limits = InterpreterLimits::default();
	let inputs = RunInputs::default();
	let dispatch = direct::prepared::prepare_dispatch(runnable, limits)?;
	let mut plain = Observer::default();
	let mut prepared = Observer::default();
	direct::run(runnable, &mut plain, &inputs, limits)?;
	direct::run_prepared(runnable, &dispatch, &mut prepared, &inputs, limits)?;

	let mut expected = Vec::new();
	for _ in 0..count {
		let signs = vec![control(2, false), control(0, true)];
		let rz = Event::Gate(
			GateKind::Rz,
			vec![value.to_bits()],
			vec![1],
			signs.clone(),
			adjoint,
		);
		let phase = Event::Gate(
			GateKind::GlobalPhase,
			vec![value.to_bits()],
			vec![],
			signs,
			adjoint,
		);
		expected.push(Event::Gate(GateKind::S, vec![], vec![1], vec![], false));
		expected.extend(if adjoint { [rz, phase] } else { [phase, rz] });
		expected.push(Event::Gate(GateKind::S, vec![], vec![1], vec![], true));
	}
	verify_eq!(plain.events, expected)?;
	verify_eq!(prepared.events, expected)?;
	let mut replay = Observer::default();
	let mut closed = dispatch.close(limits, usize::MAX, Observer::MATRIX, |_| {})?;
	closed.replay(&mut replay)?;
	verify_eq!(replay.events, expected)
}

#[gtest]
fn nested_signed_calls_control_only_the_middle_and_keep_angle_bits() -> Result<()> {
	use proptest::test_runner::{TestCaseError, TestRunner};
	let mut outside = QuantumRegionBuilder::new(1, 0)?;
	outside.parameter("theta")?;
	outside.gate(Gate::S, &[outside.qubit(0)?], &[])?;
	let limits = CompileLimits::default();
	let outside = Routine::<Unitary>::from_region(&outside.finish()?, limits)?;
	let child = rotation()?.conjugated_by(&outside, limits)?;
	let cases = (-2048_i32..=2048, proptest::bool::ANY, 0_usize..=4);
	TestRunner::deterministic().run(&cases, |(value, adjoint, count)| {
		check_nested(&child, f64::from(value) / 2048.0, adjoint, count)
			.map_err(|error| TestCaseError::fail(error.to_string()))
	})?;
	Ok(())
}

#[gtest]
fn two_finite_owners_with_local_matrix_zero_keep_their_own_payload() -> Result<()> {
	use crate::Numerical;
	let limits = CompileLimits::default();
	let policy = MatrixPolicy::default();
	let mut b = Builder::new()?;
	let wires = [b.qubit("target", 1)?, b.qubit("control", 1)?];
	let mut values = CaptureBank::default();
	for diagonal in [false, true] {
		let mut leaf = QuantumRegionBuilder::new(1, 0)?;
		let matrix =
			NumericalOperator::from_fn(2, policy, |i, j| f64::from((i == j) == diagonal).into())?;
		leaf.numerical(matrix, &[leaf.qubit(0)?], &[])?;
		let gate = Routine::<Numerical>::from_region(&leaf.finish()?, 0.0, policy, limits)?;
		let mut source = Records::with_limits(2, 0, ProgramLimits::default())?;
		let id = source.define("matrix", gate)?;
		let site = source.call(
			id,
			&[source.qubit(0)?],
			&[],
			&[Control::new(source.qubit(1)?, ControlState::Zero)],
		)?;
		let call = source.invocation(site)?.bind(&mut source.bindings(&[])?)?;
		let mut append = Append::new(&mut b, &mut values);
		let operation = append.call(source.owner(), &call)?;
		append.commit(vec![operation], &wires, &[])?;
	}
	let linked = link(b, values)?;
	let mut obs = Observer::default();
	direct::run(
		linked.verified().runnable().or_fail()?,
		&mut obs,
		&RunInputs::default(),
		InterpreterLimits::default(),
	)?;
	verify_eq!(
		obs.events,
		vec![
			Event::Matrix(vec![0], vec![control(1, false)], false, false),
			Event::Matrix(vec![0], vec![control(1, false)], false, true)
		]
	)
}

#[gtest]
fn caller_edges_move_a_whole_call_with_its_source_and_bound_angles() -> Result<()> {
	use crate::quantum::{ExpansionLimits, SourceSpan};
	let mut source = Records::with_limits(3, 0, ProgramLimits::default())?;
	let id = source.define("rotation", rotation()?)?;
	let theta = source.parameter("theta")?;
	let span = SourceSpan::new("sweep", 7, 15)?;
	source.set_source(Some(span.clone()));
	let a = source.call(id, &[source.qubit(1)?], &[Angle::pi(1, 4)?], &[])?;
	source.set_source(None);
	let b = source.call(
		id,
		&[source.qubit(0)?],
		&[Angle::parameter(theta)?.negated()?],
		&[],
	)?;
	source.depend(b, a)?;
	let mut bindings = source.bindings(&[(theta, 0.0)])?;
	let mut calls = Vec::new();
	for site in source.scheduled()? {
		let leaves = source
			.provenance()
			.source_leaves(site.provenance, ExpansionLimits::default())?;
		verify_eq!(leaves, vec![site.id])?;
		verify_eq!(site.source.as_ref(), (site.id == a).then_some(&span))?;
		calls.push(site.operation.bind(&mut bindings)?);
	}
	let linked = linked_call(source.owner(), &calls)?;
	let runnable = linked.verified().runnable().or_fail()?;
	let limits = InterpreterLimits::default();
	let inputs = RunInputs::default();
	let mut observed = Observer::default();
	direct::run(runnable, &mut observed, &inputs, limits)?;
	let mut expected = Vec::new();
	for (wire, theta) in [(0, -0.0_f64), (1, std::f64::consts::FRAC_PI_4)] {
		expected.push(Event::Gate(
			GateKind::GlobalPhase,
			vec![theta.to_bits()],
			vec![],
			vec![],
			false,
		));
		expected.push(Event::Gate(
			GateKind::Rz,
			vec![theta.to_bits()],
			vec![wire],
			vec![],
			false,
		));
	}
	verify_eq!(observed.events, expected)?;
	let dispatch = direct::prepared::prepare_dispatch(runnable, limits)?;
	let mut prepared = Observer::default();
	direct::run_prepared(runnable, &dispatch, &mut prepared, &inputs, limits)?;
	verify_eq!(prepared.events, expected)?;
	source.depend(a, b)?;
	verify_true!(matches!(
		source.scheduled(),
		Err(crate::quantum::Error::Cycle)
	))
}

#[gtest]
fn closed_exact_failure_preserves_a_nested_phase_occurrence() -> Result<()> {
	use crate::{SourceId, SourceSpan, angle, ssa::RoutineBody, symbolic, vm::RuntimeCause};
	let mut region = QuantumRegionBuilder::new(1, 0)?;
	let argument = Angle::parameter(region.parameter("theta")?)?;
	region.global_phase(argument, &[])?;
	let child = Routine::<Unitary>::from_region(&region.finish()?, CompileLimits::default())?;
	let span = SourceSpan::location(SourceId::new(5), 11..23)?;
	let limits = InterpreterLimits::default();
	for value in [f64::from_bits(1), 0.] {
		let linked = linked_rotation(&child, value, false, 1)?;
		let mut table = linked.verified().program().clone();
		let phase = table
			.routines
			.iter_mut()
			.find_map(|routine| match &mut routine.body {
				RoutineBody::Coherent(body) => body.phase.first_mut(),
				RoutineBody::ControlFlow { .. } => None,
			})
			.or_fail()?;
		// Reverify the edited angle against the original linked arguments.
		// The smallest subnormal times 2^-15500 needs more than 16,384
		// denominator bits, while each operand separately fits the limit.
		let crate::ssa::RoutineAngle::Expression(expression) = &phase.angle else {
			return fail!("expected a parameterized phase");
		};
		phase.angle = crate::ssa::RoutineAngle::Expression(expression.scaled_ratio(
			1.into(),
			std::ops::Shl::shl(dashu_int::IBig::ONE, 15_500usize),
		)?);
		phase.span = Some(span);
		let checked = table.verify_with_captures(
			linked.verified().captures().clone(),
			CompileLimits::default(),
		)?;
		let dispatch = direct::prepared::prepare_dispatch(checked.runnable().or_fail()?, limits)?;
		let mut observed = 0usize;
		let result = dispatch.close(limits, usize::MAX, Observer::MATRIX, |_| {
			observed = observed.saturating_add(1);
		});
		if value.to_bits() == 0 {
			let mut replay = Observer::default();
			result?.replay(&mut replay)?;
			verify_eq!(replay.events.len(), 1)?;
		} else {
			let failure = result.err().or_fail()?;
			verify_eq!(observed, 0)?;
			verify_true!(matches!(
				failure.cause,
				RuntimeCause::Angle(angle::Error::Symbolic(symbolic::Error::Exact(
					symbolic::ExactError::CoefficientLimit
				)))
			))?;
			verify_eq!(failure.span.as_deref(), Some(&span))?;
		}
	}
	Ok(())
}
