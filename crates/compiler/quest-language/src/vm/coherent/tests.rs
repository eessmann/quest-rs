//! Compare independently linked definitions at the backend request boundary.
mod finite;
use super::Coherent;
use crate::{
	Angle, GateKind, Routine, Unitary,
	quantum::{ControlState, Gate, QuantumRegionBuilder},
	routine::{
		Kind,
		link::{Import, link},
	},
	semantic::CompileLimits,
	ssa::{
		self, CallModifiers, Captures, CoherentBody, CoherentInstruction, CoherentOperation as Op,
		Interface, LinearType, RepeatCount, Repetition, RoutineAngle, RoutineBinding, RoutineBody,
		RoutineProgram, Slot, Type, VerifiedRoutineProgram,
	},
	vm::{
		GateRequest, InterpreterLimits, QuantumBackend, QuantumControl, RuntimeCause, RuntimeError,
		caller::{Invocation, Progress},
		execution::Wires,
		repetition::BoundPower,
	},
};
use googletest::prelude::*;
use std::{io, num::NonZeroUsize};

// An independently verified caller with an explicit wire projection. Link
// through a declared import so modified views also exercise forwarding calls.
pub(in crate::vm) fn linked<K: Kind>(
	child: &Routine<K>,
	projection: &[usize],
	angles: &[f64],
) -> Result<VerifiedRoutineProgram> {
	linked_calls(child, &[(projection, angles)])
}

fn linked_calls<K: Kind>(
	child: &Routine<K>,
	sites: &[(&[usize], &[f64])],
) -> Result<VerifiedRoutineProgram> {
	let limits = CompileLimits::default();
	let mut table = RoutineProgram::with_capacity(1, 0, child.num_qubits(), limits)?;
	let mut values = table.value_allocator(limits)?;
	let import = table.routine_id(1);
	let mut body = CoherentBody::default();
	for index in 0..child.num_qubits() {
		table.slots.push(Slot {
			id: table.slot_id(index),
			region: table.entry,
			name: String::new(),
			ty: Type::Qubit(1),
			mutable: true,
			reference: true,
			interface: Interface::Parameter,
		});
		let input = values.allocate_linear(LinearType::Qubit)?;
		body.linear_outputs.push(input.id);
		body.linear_arguments.push(input);
	}
	for &(projection, angles) in sites {
		let mut call = CoherentInstruction {
			operation: Op::Call(RoutineBinding {
				routine: import,
				wires: projection.to_vec(),
				angles: angles
					.iter()
					.map(|&radians| RoutineAngle::Bound {
						radians,
						target: None,
					})
					.collect(),
			}),
			modifiers: CallModifiers::default(),
			linear_operands: vec![],
			linear_results: vec![],
			span: None,
		};
		for id in &mut body.linear_outputs {
			let result = values.allocate_linear(LinearType::Qubit)?;
			call.linear_operands.push(*id);
			*id = result.id;
			call.linear_results.push(result);
		}
		body.instructions.push(call);
	}
	let token = values.allocate_linear(LinearType::Order)?;
	body.linear_outputs.push(token.id);
	body.linear_arguments.push(token);

	table.routines.push(ssa::Routine {
		id: table.entry,
		name: String::new(),
		parameters: table.slots.iter().map(|s| s.id).collect(),
		result: Type::Void,
		kind: K::KIND,
		body: RoutineBody::Coherent(body),
	});
	Ok(link(
		&table,
		&Captures::default(),
		&[Import::new(import, child)],
		limits,
	)?
	.verified()
	.clone())
}

#[derive(Default)]
pub(in crate::vm) struct Call<'a> {
	pub operands: &'a [Wires],
	pub controls: &'a [ControlState],
	pub adjoint: bool,
	pub repeat: RepeatCount,
	pub limits: InterpreterLimits,
}

impl Call<'_> {
	pub(in crate::vm) fn run<B: QuantumBackend>(
		self,
		program: &VerifiedRoutineProgram,
		backend: &mut B,
	) -> std::result::Result<usize, RuntimeError<B::Error>> {
		let power = BoundPower::bind(
			&CallModifiers {
				controls: vec![],
				repeat: Repetition::Fixed(self.repeat),
				adjoint: self.adjoint,
			},
			|_| Err(RuntimeCause::Uninitialized),
		)
		.map_err(|cause| crate::vm::Fault::bare(cause).finish())?;
		let invocation = Invocation {
			routine: program.program().entry,
			width: self
				.operands
				.iter()
				.map(|w| w.width)
				.max()
				.and_then(NonZeroUsize::new)
				.unwrap_or(NonZeroUsize::MIN),
			power,
			angles: &[],
		};
		let progress = Progress {
			context: &[],
			steps: 0,
			instruction: 0,
			span: None,
			completed_measurements: 0,
			completed_resets: 0,
		};
		Coherent::new(
			crate::vm::interface::Handlers::<B>::admit(program)?.program,
			self.limits,
			self.controls.len(),
		)?
		.execute(
			invocation,
			progress,
			self.operands,
			self.controls,
			None,
			backend,
		)
	}
}

type Request = (GateKind, Vec<f64>, Vec<usize>, Vec<QuantumControl>, bool);
#[derive(Default)]
struct Trace(Vec<Request>);

impl QuantumBackend for Trace {
	type Error = io::Error;
	fn apply_gate(&mut self, request: GateRequest<'_>) -> io::Result<()> {
		self.0.push((
			request.gate,
			request.parameters.to_vec(),
			request.targets.to_vec(),
			request.controls.to_vec(),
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
		Err(io::Error::other("unexpected source barrier"))
	}
}

pub(in crate::vm) const fn wire(base: usize) -> Wires {
	Wires { base, width: 1 }
}

#[gtest]
fn adjoint_reverses_lanes_tied_phases_and_gates_across_a_finite_fence() -> Result<()> {
	use GateKind::{GlobalPhase, Rz, X};
	let limits = CompileLimits::default();
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	let q = builder.qubit(0)?;
	let theta = Angle::parameter(builder.parameter("theta")?)?;
	builder.global_phase(Angle::radians(-0.0)?, &[])?;
	builder.gate(Gate::X, &[q], &[])?;
	builder.barrier(&[q])?;
	builder.global_phase(Angle::radians(0.125)?, &[])?;
	builder.global_phase(Angle::radians(0.25)?, &[])?;
	builder.gate(Gate::Rz(theta), &[q], &[])?;
	builder.global_phase(Angle::radians(-0.5)?, &[])?;
	let child = Routine::<Unitary>::from_region(&builder.finish()?, limits)?;
	let checked = linked(&child, &[0], &[1.25])?;
	let mut trace = Trace::default();
	Call {
		operands: &[Wires { base: 3, width: 2 }, wire(1)],
		controls: &[ControlState::Zero],
		adjoint: true,
		repeat: RepeatCount::ONE.checked_mul(2)?,
		..Call::default()
	}
	.run(&checked, &mut trace)?;
	let c = vec![QuantumControl {
		qubit: 1,
		positive: false,
	}];
	let mut expected = Vec::new();
	for lane in [4, 3, 4, 3] {
		expected.extend([
			(GlobalPhase, vec![-0.5], vec![], c.clone(), true),
			(Rz, vec![1.25], vec![lane], c.clone(), true),
			(GlobalPhase, vec![0.25], vec![], c.clone(), true),
			(GlobalPhase, vec![0.125], vec![], c.clone(), true),
			(X, vec![], vec![lane], c.clone(), true),
			(GlobalPhase, vec![-0.0], vec![], c.clone(), true),
		]);
	}
	verify_eq!(trace.0, expected)?;
	verify_eq!(trace.0[5].1[0].to_bits(), (-0.0_f64).to_bits())
}

#[gtest]
fn reversed_select_preserves_signs_and_controls_only_the_conjugation_middle() -> Result<()> {
	use ControlState::{One, Zero};
	let limits = CompileLimits::default();
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	builder.gate(Gate::S, &[builder.qubit(0)?], &[])?;
	let outside = Routine::<Unitary>::from_region(&builder.finish()?, limits)?;
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	builder.gate(Gate::H, &[builder.qubit(0)?], &[])?;
	let middle = Routine::<Unitary>::from_region(&builder.finish()?, limits)?;
	let arm = middle.conjugated_by(&outside, limits)?;
	let choice = arm
		.controlled(&[Zero], limits)?
		.pow(-2)?
		.select(&arm.controlled(&[One], limits)?, limits)?
		.controlled(&[Zero, One], limits)?;
	let checked = linked(&choice, &[2, 0, 4, 1, 3], &[])?;
	let mut trace = Trace::default();
	Call {
		operands: &[wire(3), wire(1), wire(2), wire(5), wire(4), wire(0)],
		controls: &[One],
		adjoint: true,
		..Call::default()
	}
	.run(&checked, &mut trace)?;
	let control = |qubit, positive| QuantumControl { qubit, positive };
	let mut expected = vec![];
	for positive in [true, false, false] {
		let controls = vec![
			control(0, true),
			control(1, false),
			control(5, true),
			control(4, positive),
			control(3, positive),
		];
		expected.extend([
			(GateKind::S, vec![], vec![2], vec![], false),
			(GateKind::H, vec![], vec![2], controls, positive),
			(GateKind::S, vec![], vec![2], vec![], true),
		]);
	}
	verify_eq!(trace.0, expected)
}

#[gtest]
fn a_missing_matrix_handler_stops_the_whole_call_before_its_first_gate() -> Result<()> {
	use crate::{MatrixPolicy, Numerical, NumericalOperator};
	let limits = CompileLimits::default();
	let policy = MatrixPolicy::default();
	let operator = NumericalOperator::from_fn(2, policy, |i, j| {
		num_complex::Complex64::from(f64::from(i != j))
	})?;
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	let q = builder.qubit(0)?;
	builder.gate(Gate::H, &[q], &[])?;
	builder.numerical(operator, &[q], &[])?;
	let leaf = Routine::<Numerical>::from_region(&builder.finish()?, 0.0, policy, limits)?;
	let mut trace = Trace::default();
	let mut run = |child: &Routine<Numerical>| -> Result<_> {
		Ok(Call {
			operands: &[wire(0)],
			..Call::default()
		}
		.run(&linked(child, &[0], &[])?, &mut trace))
	};
	let failure = run(&leaf)?.err().or_fail()?;
	verify_true!(matches!(failure.cause, RuntimeCause::Unsupported("matrix")))?;
	run(&leaf.repeat(0)?)??;
	verify_true!(trace.0.is_empty())
}

#[derive(Default)]
struct Counter(usize);

impl QuantumBackend for Counter {
	type Error = io::Error;
	fn apply_gate(&mut self, request: GateRequest<'_>) -> io::Result<()> {
		if request.gate != GateKind::X
			|| request.targets != [4]
			|| request.controls
				!= [QuantumControl {
					qubit: 0,
					positive: false,
				}] {
			return Err(io::Error::other("unexpected counted request"));
		}
		self.0 = self
			.0
			.checked_add(1)
			.ok_or_else(|| io::Error::other("overflow"))?;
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
fn a_million_fixed_calls_take_the_same_memory_and_binding_steps_as_one() -> Result<()> {
	let compile = CompileLimits::default();
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	builder.gate(Gate::X, &[builder.qubit(0)?], &[])?;
	let leaf = Routine::<Unitary>::from_region(&builder.finish()?, compile)?
		.controlled(&[ControlState::Zero], compile)?;
	let measure = |count: usize| -> Result<_> {
		let checked = linked(&leaf.repeat(count)?, &[1, 0], &[])?;
		// The caller, modified view and leaf each cost a frame and a site.
		let mut limits = InterpreterLimits {
			call_frames: 3,
			steps: count.checked_add(6).or_fail()?,
			storage_bytes: 4096,
		};
		let bytes = super::storage_bytes(&checked, limits, 0).or_fail()?;
		verify_le!(bytes, 4096)?;
		limits.storage_bytes = bytes;
		let run = |limits, counter: &mut Counter| {
			Call {
				limits,
				operands: &[wire(0), wire(4)],
				..Call::default()
			}
			.run(&checked, counter)
		};
		let mut counter = Counter::default();
		let failure = |short| -> Result<_> {
			let mut backend = Counter::default();
			let error = run(short, &mut backend).err().or_fail()?;
			verify_eq!(backend.0, 0)?;
			Ok(error.cause)
		};
		verify_true!(matches!(
			failure(InterpreterLimits {
				storage_bytes: bytes.checked_sub(1).or_fail()?,
				..limits
			})?,
			RuntimeCause::StorageLimit
		))?;
		verify_true!(matches!(
			failure(InterpreterLimits {
				steps: limits.steps.checked_sub(1).or_fail()?,
				..limits
			})?,
			RuntimeCause::StepLimit
		))?;
		verify_true!(matches!(
			failure(InterpreterLimits {
				call_frames: 2,
				..limits
			})?,
			RuntimeCause::FrameLimit
		))?;
		let mut result = None;
		let allocations = allocation_counter::measure(|| result = Some(run(limits, &mut counter)));
		verify_eq!(result.or_fail()??, limits.steps)?;
		verify_eq!(counter.0, count)?;
		verify_le!(usize::try_from(allocations.bytes_max)?, bytes)?;
		Ok((bytes, allocations.bytes_max, allocations.bytes_total))
	};
	verify_eq!(measure(1)?, measure(1_000_000)?)
}

#[gtest]
fn a_deep_adjoint_walk_skips_a_maximum_repeat_of_an_empty_subtree_between_phases() -> Result<()> {
	const DEPTH: usize = 2048;
	let compile = CompileLimits {
		call_depth: DEPTH + 1,
		..CompileLimits::default()
	};
	let mut table = RoutineProgram::with_capacity(DEPTH + 1, 0, 0, compile)?;
	let mut values = table.value_allocator(compile)?;
	let phase = |radians, before_instruction, adjoint, repeat| ssa::PhaseTerm {
		angle: RoutineAngle::Bound {
			radians,
			target: None,
		},
		before_instruction,
		adjoint,
		repeat,
		span: None,
	};
	let operation = |operation, repeat| CoherentInstruction {
		operation,
		modifiers: CallModifiers {
			repeat,
			..CallModifiers::default()
		},
		linear_operands: vec![],
		linear_results: vec![],
		span: None,
	};
	for index in 0..=DEPTH {
		let token = values.allocate_linear(LinearType::Order)?;
		let mut body = CoherentBody {
			linear_outputs: vec![token.id],
			linear_arguments: vec![token],
			..CoherentBody::default()
		};
		if index == DEPTH {
			body.instructions
				.push(operation(Op::Fence, RepeatCount::ONE));
			body.phase
				.push(phase(0.75, 0, false, RepeatCount::ONE.checked_mul(0)?));
		} else {
			let next = index.checked_add(1).or_fail()?;
			let count = if next == DEPTH {
				body.phase = vec![
					phase(0.5, 0, true, RepeatCount::ONE),
					phase(0.25, 1, false, RepeatCount::ONE.checked_mul(2)?),
				];
				usize::MAX
			} else {
				1
			};
			let child = RoutineBinding {
				routine: table.routine_id(next),
				wires: vec![],
				angles: vec![],
			};
			body.instructions.push(operation(
				Op::Call(child),
				RepeatCount::ONE.checked_mul(count)?,
			));
		}
		table.routines.push(ssa::Routine {
			id: table.routine_id(index),
			name: String::new(),
			parameters: vec![],
			result: Type::Void,
			kind: ssa::RoutineKind::Unitary,
			body: RoutineBody::Coherent(body),
		});
	}
	let checked = table.verify(compile)?;
	let run = |call_frames, trace: &mut Trace| {
		Call {
			limits: InterpreterLimits {
				call_frames,
				..InterpreterLimits::default()
			},
			adjoint: true,
			..Call::default()
		}
		.run(&checked, trace)
	};
	let mut trace = Trace::default();
	let failure = run(DEPTH, &mut trace).err().or_fail()?;
	verify_true!(matches!(failure.cause, RuntimeCause::FrameLimit))?;
	verify_true!(trace.0.is_empty())?;
	run(DEPTH + 1, &mut trace)?;
	verify_eq!(
		trace.0,
		vec![
			(GateKind::GlobalPhase, vec![0.25], vec![], vec![], true),
			(GateKind::GlobalPhase, vec![0.25], vec![], vec![], true),
			(GateKind::GlobalPhase, vec![0.5], vec![], vec![], false),
		]
	)
}

#[gtest]
fn a_handle_weakened_to_effectful_keeps_its_forwarded_controls_and_direction() -> Result<()> {
	let limits = CompileLimits::default();
	let mut b = QuantumRegionBuilder::new(1, 0)?;
	b.gate(Gate::S, &[b.qubit(0)?], &[])?;
	let child = Routine::<Unitary>::from_region(&b.finish()?, limits)?;
	let weak: Routine<crate::Effectful> = child
		.controlled(&[ControlState::Zero], limits)?
		.adjoint()
		.into();
	let template = linked(&child, &[0], &[])?;
	let table = template.program();
	let import = table.routine_id(table.routines.len());
	let imported = link(
		table,
		template.captures(),
		&[Import::new(import, &weak.repeat(2)?)],
		limits,
	)?;
	// Make the imported declaration the synthetic root and publish the
	// edit independently. The caller requests plain forward execution.
	let mut table = imported.verified().program().clone();
	table.entry = table
		.routines
		.iter()
		.find(|row| row.kind == ssa::RoutineKind::Effectful)
		.or_fail()?
		.id;
	let checked = table.verify_with_captures(imported.verified().captures().clone(), limits)?;
	let mut trace = Trace::default();
	Call {
		operands: &[wire(4), wire(3)],
		..Call::default()
	}
	.run(&checked, &mut trace)?;
	let request = (
		GateKind::S,
		vec![],
		vec![4],
		vec![QuantumControl {
			qubit: 3,
			positive: false,
		}],
		true,
	);
	verify_eq!(trace.0, vec![request; 2])
}

#[gtest]
fn the_same_entry_rebinds_both_angles_and_wires_for_each_path() -> Result<()> {
	let mut b = QuantumRegionBuilder::new(2, 0)?;
	let a = Angle::parameter(b.parameter("a")?)?;
	let b_angle = Angle::parameter(b.parameter("b")?)?;
	b.gate(Gate::Rz(a), &[b.qubit(0)?], &[])?;
	b.gate(Gate::Ry(b_angle), &[b.qubit(1)?], &[])?;
	let child = Routine::<Unitary>::from_region(&b.finish()?, CompileLimits::default())?;
	let checked = linked_calls(
		&child,
		&[(&[0, 1], &[0.125, 1.5]), (&[1, 0], &[1.5, -0.25])],
	)?;
	let mut trace = Trace::default();
	Call {
		operands: &[wire(7), wire(2)],
		adjoint: true,
		..Call::default()
	}
	.run(&checked, &mut trace)?;
	verify_eq!(
		trace.0,
		vec![
			(GateKind::Ry, vec![-0.25], vec![7], vec![], true),
			(GateKind::Rz, vec![1.5], vec![2], vec![], true),
			(GateKind::Ry, vec![1.5], vec![2], vec![], true),
			(GateKind::Rz, vec![0.125], vec![7], vec![], true),
		]
	)
}
