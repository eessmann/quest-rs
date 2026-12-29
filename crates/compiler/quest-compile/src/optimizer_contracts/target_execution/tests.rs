use super::TargetProgram;
use crate::TargetOptimize;
use crate::{
	CostProfile, DeploymentKind, DeploymentSnapshot, Gate, NativeWeights, OptimizationTarget,
	QuantumRegionBuilder,
};
use googletest::prelude::*;

#[gtest]
fn converting_finite_targets_keeps_schedule_identity_claim_and_live_allowances() -> Result<()> {
	let deployment =
		DeploymentSnapshot::new(DeploymentKind::StateVector, 1, false, false, false, 0, 1, 2)?;
	for profile in [
		CostProfile::CliffordTV2,
		CostProfile::NativeV2(NativeWeights::default()),
	] {
		let target = OptimizationTarget::once(deployment, profile)?;
		let mut builder = QuantumRegionBuilder::new(1, 1)?;
		let wire = builder.qubit(0)?;
		builder.gate(Gate::X, &[wire], &[])?;
		builder.gate(Gate::Z, &[wire], &[])?;
		let region = builder.finish()?.bind(&[])?.optimize_for(&target)?;
		let ledger = region.ledger().clone();
		let usage = ledger.usage();
		let identity = (
			region.source_snapshot_id(),
			region.snapshot_id(),
			*region.claim(),
		);
		let ids = region
			.instructions()
			.iter()
			.map(crate::Instruction::id)
			.collect::<Vec<_>>();
		let fused = region.is_fused();
		verify_eq!(fused, matches!(profile, CostProfile::NativeV2(_)))?;
		let program = TargetProgram::from(region);
		verify_eq!(program.deployment(), deployment)?;
		verify_eq!(
			(
				program.source_snapshot_id(),
				program.snapshot_id(),
				*program.claim()
			),
			identity
		)?;
		verify_eq!(program.fused_window_count(), usize::from(fused))?;
		verify_eq!(program.report().claim(), program.claim())?;
		let schedule = program.finite().or_fail()?;
		verify_eq!(schedule.num_bits, 1)?;
		verify_eq!(
			schedule
				.instructions
				.iter()
				.map(crate::Instruction::id)
				.collect::<Vec<_>>(),
			ids
		)?;
		verify_eq!(ledger.usage(), usage)?;
		drop(program);
		verify_eq!(ledger.usage().retained_bytes, 0)?;
	}
	Ok(())
}

use quest_language::vm::{self, GateRequest, InterpreterLimits, QuantumBackend, RunInputs};
use std::io;

type Request = (
	super::replay::PhysicalId,
	crate::Operation,
	Vec<usize>,
	Vec<(usize, bool)>,
);
#[derive(Default)]
struct Recorder {
	requests: Vec<Request>,
	bit: bool,
	events: Vec<&'static str>,
}

impl QuantumBackend for Recorder {
	type Error = io::Error;
	const MATRIX: Option<vm::MatrixHandler<Self>> = Some(|backend, request| {
		backend.events.push(if request.capture == 0 {
			"capture zero"
		} else {
			"another capture"
		});
		Ok(())
	});
	const PAYLOAD: Option<vm::PayloadHandler<Self>> = Some(|backend, _, _| {
		backend.events.push("matrix");
		Ok(())
	});
	fn apply_gate(&mut self, _: GateRequest<'_>) -> io::Result<()> {
		self.events.push("gate");
		Ok(())
	}
	fn measure(&mut self, _: usize) -> io::Result<bool> {
		self.events.push("measure");
		Ok(self.bit)
	}
	fn reset(&mut self, _: usize) -> io::Result<()> {
		self.events.push("reset");
		Ok(())
	}
	fn barrier(&mut self, _: &[usize]) -> io::Result<()> {
		self.events.push("barrier");
		Ok(())
	}
}

#[gtest]
fn finite_thresholds_preserve_skipped_parameters_measurement_store_and_join() -> Result<()> {
	for nested in [None, Some(true), Some(false)] {
		finite_thresholds(nested)?;
	}
	Ok(())
}

fn guarded_schedule(nested: Option<bool>) -> Result<crate::RegionPlan> {
	use crate::{Angle, MatrixPolicy, NumericalOperator};
	let mut b = QuantumRegionBuilder::new(1, 1)?;
	let q = b.qubit(0)?;
	let c = b.bit(0)?;
	b.measure(q, c)?;
	b.gate_if(c, true, Gate::Rx(Angle::radians(0.25)?), &[q], &[])?;
	b.reset(q)?;
	b.barrier(&[])?;
	b.global_phase(Angle::radians(0.5)?, &[])?;
	let matrix = NumericalOperator::from_view(
		faer::Mat::<num_complex::Complex64>::identity(2, 2).as_ref(),
		MatrixPolicy::default(),
	)?;
	b.numerical(matrix.clone(), &[q], &[])?;
	b.channel(vec![matrix], &[q], 1e-10)?;
	let source = b.finish()?;
	let source = if let Some(expected) = nested {
		let mut occurrences = source.occurrences().clone();
		let guard = occurrences.get_mut(1).or_fail()?;
		let crate::SemanticOperation::Conditional { operation, .. } = &mut guard.operation else {
			return Err(io::Error::other("missing finite guard").into());
		};
		**operation = crate::SemanticOperation::Conditional {
			bit: c,
			expected,
			operation: operation.clone(),
		};
		crate::QuantumRegion::from_parts(
			source.owner(),
			1,
			1,
			vec![],
			occurrences,
			vec![],
			source.limits(),
			source.provenance_arc().clone(),
		)?
	} else {
		source
	};
	Ok(source.bind(&[])?.plan()?)
}

fn finite_thresholds(nested: Option<bool>) -> Result<()> {
	use super::finite::{Debits, Step};
	let plan = guarded_schedule(nested)?;
	let original = super::super::compile_target_instructions(1, 1, plan.instructions())?;
	let mut debits = Debits::new(1, 1)?;
	for item in plan.instructions() {
		debits.include(item.operation())?;
	}
	for bit in [false, true] {
		// Entry, qubit, typed bit and both captures cost eight, even if Rx is skipped.
		let total = match (bit, nested) {
			(false, _) => 26,
			(true, None) => 30,
			(true, Some(false)) => 32,
			(true, Some(true)) => 36,
		};
		for limit in 0..=total {
			let mut backend = Recorder {
				bit,
				..Default::default()
			};
			let old = vm::Interpreter::new(InterpreterLimits {
				steps: limit,
				..Default::default()
			})
			.run_prepared(
				&original.ssa,
				&original.dispatch,
				&mut backend,
				&RunInputs::default(),
				&original.captures,
			);
			let mut events = Vec::new();
			let attempted = (|| {
				let mut steps = debits.start(limit)?;
				steps.charge(Step::Primitive)?;
				events.push("measure");
				steps.charge(Step::Store)?;
				steps.charge(Step::Condition)?;
				if bit {
					if nested.is_some() {
						steps.charge(Step::Condition)?;
					}
					if nested != Some(false) {
						steps.charge(Step::Primitive)?;
						events.push("gate");
						if nested.is_some() {
							steps.charge(Step::Join)?;
						}
					}
					steps.charge(Step::Join)?;
				}
				for name in ["reset", "barrier", "gate", "matrix", "matrix"] {
					steps.charge(Step::Primitive)?;
					events.push(name);
				}
				steps.finish()
			})();
			verify_eq!(backend.events, events)?;
			if limit == total {
				let result = old?;
				verify_eq!(result.steps, total)?;
				verify_eq!(attempted?, total)?;
				verify_eq!(result.completed_measurements, 1)?;
				verify_eq!(result.completed_resets, 1)?;
				let value =
					quest_language::classical::ScalarValue::bitstring(if bit { "1" } else { "0" })?;
				verify_eq!(
					result.outputs.get("c0"),
					Some(&vm::ClassicalValue::Scalar(value))
				)?;
			} else {
				let failure = old.err().or_fail()?;
				verify_true!(matches!(failure.cause, vm::RuntimeCause::StepLimit))?;
				verify_true!(attempted.is_err())?;
				verify_eq!(failure.completed_measurements, usize::from(limit >= 10))?;
				verify_eq!(
					failure.completed_resets,
					usize::from(events.contains(&"reset"))
				)?;
			}
		}
	}
	Ok(())
}

use crate::{
	BudgetLedger, OptimizerSnapshot, PortableProvenance, TargetOptions,
	structured::source::{Invocation, Template},
};
use quest_language::{
	GateKind, SourceId, SourceMap, SourceSnapshot,
	ssa::Captures,
	syntax,
	vm::direct::{
		self,
		prepared::{
			AdmissionEvent, Closed, Prepared, PreparedDispatch, ProfileOperation, prepare_dispatch,
		},
	},
};
use std::ops::ControlFlow::{Break, Continue};

fn compile(text: &str) -> Result<Invocation> {
	let source = SourceSnapshot::new(SourceId::new(1), "target.qasm", text);
	let tokens = syntax::lex(&source, syntax::ParseLimits::default())?;
	let template = Template::load(&tokens, SourceMap::try_from(vec![source])?, vec![])?;
	Ok(template.bind(&Captures::default(), &[])?)
}

fn path(input: &Invocation) -> PortableProvenance {
	PortableProvenance::unchanged(OptimizerSnapshot::Structured(input.verified().snapshot()))
}

fn dispatch(input: &Invocation) -> Result<PreparedDispatch> {
	Ok(prepare_dispatch(
		input.verified().runnable().or_fail()?,
		InterpreterLimits::default(),
	)?)
}

fn options(width: usize) -> Result<TargetOptions> {
	let deployment = DeploymentSnapshot::new(
		DeploymentKind::StateVector,
		width,
		false,
		false,
		false,
		0,
		1,
		1 << width,
	)?;
	Ok(TargetOptions::default_for(OptimizationTarget::once(
		deployment,
		CostProfile::default(),
	)?))
}

#[gtest]
fn a_stale_dispatch_cannot_enter_the_target_even_when_no_gate_changes() -> Result<()> {
	let text = "qubit q; h q;";
	let first = compile(text)?;
	let next = compile(text)?;
	let prepared = dispatch(&first)?;
	let options = options(1)?;
	let ledger = BudgetLedger::new(options.limits());
	let stale = next
		.publication(&path(&next))?
		.publish_target(&options, &prepared, &ledger);
	verify_true!(stale.is_err())?;
	verify_eq!(ledger.usage(), crate::BudgetUsage::default())?;
	let target = first
		.publication(&path(&first))?
		.publish_target(&options, &prepared, &ledger)?;
	let plan = target.as_target_plan();
	verify_eq!(
		plan.source_snapshot_id,
		OptimizerSnapshot::Structured(first.verified().snapshot())
	)?;
	verify_eq!(plan.snapshot_id, target.snapshot_id())?;
	verify_eq!(plan.claim, target.report().claim())?;
	verify_eq!(plan.rewrites().len(), 0)?;
	verify_eq!(plan.num_qubits, 1)?;
	verify_eq!(plan.deployment, options.target().deployment())?;
	let published: &PreparedDispatch<Prepared> = target.structured().or_fail()?.dispatch();
	let mut closed: PreparedDispatch<Closed<vm::MatrixHandler<Recorder>>> = published.close(
		InterpreterLimits::default(),
		usize::MAX,
		Recorder::MATRIX,
		|_| {},
	)?;
	let id = prepared.gates().next().or_fail()?.0;
	verify_eq!(closed.gates().next().or_fail()?.0, id)?;
	verify_true!(closed.binding(id).is_some())?;
	verify_eq!(closed.num_qubits(), published.num_qubits())?;
	verify_eq!(closed.program_bytes(), published.program_bytes())?;
	verify_eq!(closed.output_storage(), published.output_storage())?;
	let mut backend = Recorder::default();
	closed.replay(&mut backend)?;
	verify_eq!(backend.events, ["gate"])?;
	// A second selection can keep exactly the same lane table. Its
	// deployment and claim nevertheless belong to another target.
	let second = first
		.publication(&path(&first))?
		.publish_target(&options, &prepared, &ledger)?;
	let selected = target.structured().or_fail()?;
	let other = second.structured().or_fail()?;
	verify_ne!(target.snapshot_id(), second.snapshot_id())?;
	verify_eq!(other.dispatch().gates().next().or_fail()?.0, id)?;
	let mut bindings = vec![];
	let mut admitted = selected.close(
		InterpreterLimits::default(),
		usize::MAX,
		Recorder::MATRIX,
		None::<fn(&mut Recorder, super::replay::Visit<'_>) -> io::Result<()>>,
		|event| {
			if let AdmissionEvent::Builtin { count, request } = event {
				bindings.push((count, request.gate, request.targets.to_vec()));
			}
			Continue(())
		},
	)?;
	verify_eq!(bindings, [(1, GateKind::H, vec![0])])?;
	verify_eq!(admitted.dispatch().output(), closed.output())?;
	verify_eq!(admitted.dispatch().gates().next().or_fail()?.0, id)?;
	let mut backend = Recorder::default();
	verify_true!(other.closed_physical(&admitted).is_err())?;
	verify_true!(other.replay(&mut admitted, &mut backend).is_err())?;
	verify_true!(backend.events.is_empty())?;
	selected.replay(&mut admitted, &mut backend)?;
	verify_eq!(backend.events, ["gate"])?;
	drop(second);
	verify_eq!(
		published.gates().next().or_fail()?.0,
		prepared.gates().next().or_fail()?.0
	)?;
	verify_ge!(
		ledger.usage().retained_bytes,
		u64::try_from(prepared.retained_bytes())?
	)?;
	drop(target);
	verify_eq!(ledger.usage().retained_bytes, 0)
}

#[gtest]
fn a_product_removes_displaced_fixed_and_late_lanes_but_keeps_the_survivor() -> Result<()> {
	for text in [
		"qubit[2] q; negctrl @ x q[1], q[0]; negctrl @ z q[1], q[0]; barrier q; h q[0];",
		"def pair(qubit a, qubit b) { negctrl @ x a,b; negctrl @ z a,b; } qubit[2] q; pair(q[1],q[0]); h q[0];",
	] {
		let input = compile(text)?;
		let source = dispatch(&input)?;
		let options = options(2)?;
		let ledger = BudgetLedger::new(options.limits());
		let target = input
			.publication(&path(&input))?
			.publish_target(&options, &source, &ledger)?;
		verify_eq!(target.fused_window_count(), 1)?;
		let plan = target.as_target_plan();
		let window = plan.rewrites().next().or_fail()?;
		verify_eq!(window.inputs.len(), 2)?;
		verify_eq!(window.interface.len(), 2)?;
		verify_eq!(window.outputs.len(), 2)?;
		let selected = target.structured().or_fail()?;
		let mismatched = input.publication(&path(&input))?.publish_target(
			&options,
			selected.dispatch(),
			&ledger,
		);
		verify_true!(mismatched.is_err())?;
		verify_eq!(source.gates().count(), 3)?;
		verify_eq!(selected.dispatch().gates().count(), 1)?;
		verify_eq!(
			selected.dispatch().fixed_gates().next().or_fail()?.1.gate,
			quest_language::GateKind::H
		)?;
		for (id, _) in source.gates() {
			verify_true!(selected.dispatch().binding(id).is_none())?;
		}
		let mut recorder = Recorder::default();
		direct::run_prepared(
			input.verified().runnable().or_fail()?,
			&source,
			&mut recorder,
			&RunInputs::default(),
			InterpreterLimits::default(),
		)?;
		verify_eq!(
			recorder.events.iter().filter(|&&op| op == "gate").count(),
			3
		)?;
	}
	Ok(())
}

fn observe_pair(backend: &mut Recorder, request: super::replay::Visit<'_>) -> io::Result<()> {
	let ([target], [control]) = (request.targets, request.controls) else {
		return Err(io::Error::other("missing mapped operands"));
	};
	let crate::Operation::Numerical { matrix, .. } = request.physical.operation else {
		return Err(io::Error::other("expected signed numerical product"));
	};
	if control.positive || matrix.view()[(1, 0)] != num_complex::Complex64::new(-1., 0.) {
		return Err(io::Error::other("wrong product or control"));
	}
	backend.events.push(match (control.qubit, *target) {
		(0, 1) => "0→1",
		(1, 0) => "1→0",
		_ => return Err(io::Error::other("wrong actuals")),
	});
	Ok(())
}

#[gtest]
fn procedures_bind_each_visit_and_keep_source_step_failures_before_emission() -> Result<()> {
	let text = "def pair(qubit a, qubit b) { negctrl @ x a,b; negctrl @ z a,b; } qubit[2] q; h q[0]; pair(q[1],q[0]); pair(q[0],q[1]);";
	let input = compile(text)?;
	let source = dispatch(&input)?;
	let options = options(2)?;
	let ledger = BudgetLedger::new(options.limits());
	let target = input
		.publication(&path(&input))?
		.publish_target(&options, &source, &ledger)?;
	let selected = target.structured().or_fail()?;
	let mut physical = selected.physical();
	verify_eq!(physical.next().or_fail()?.id.target, target.snapshot_id())?;
	verify_true!(physical.next().is_none())?;
	let inputs = RunInputs::default();
	let runnable = input.verified().runnable().or_fail()?;
	let mut recorder = Recorder::default();
	let refused = selected
		.run(&mut recorder, &inputs, InterpreterLimits::default(), None)
		.err()
		.or_fail()?;
	verify_true!(matches!(refused.cause, vm::RuntimeCause::Unsupported(_)))?;
	verify_true!(recorder.events.is_empty())?;
	let total = direct::run_prepared(
		runnable,
		&source,
		&mut recorder,
		&inputs,
		InterpreterLimits::default(),
	)?;
	verify_eq!(recorder.events, ["gate"; 5])?;
	let exact = InterpreterLimits {
		steps: total.steps,
		..Default::default()
	};
	let admit = |limits, allowance| {
		selected.close(
			limits,
			allowance,
			Recorder::MATRIX,
			Some(observe_pair),
			|_| Continue(()),
		)
	};
	let mut result = None;
	let setup = allocation_counter::measure(|| {
		result = Some(admit(exact, usize::MAX));
	});
	let closed = result.or_fail()??;
	verify_eq!(closed.dispatch().output(), &total)?;
	verify_eq!(closed.dispatch().gates().count(), 1)?;
	verify_eq!(selected.closed_physical(&closed)?.count(), 1)?;
	let peak = closed.peak_bytes();
	let retained = closed.retained_bytes();
	drop(closed);
	verify_le!(usize::try_from(setup.bytes_max)?, peak)?;
	verify_le!(usize::try_from(setup.bytes_current)?, retained)?;
	eprintln!("selected pair, retained {retained}, peak {peak}, {setup:?}");
	let short = admit(exact, peak.checked_sub(1).or_fail()?)
		.err()
		.or_fail()?;
	verify_true!(matches!(short.cause, vm::RuntimeCause::StorageLimit))?;
	verify_eq!(admit(exact, peak)?.dispatch().output(), &total)?;
	// Independently locate the ordinary interpreter's first successful
	// storage allowance with the same active physical interface.
	let (mut lo, mut hi) = (0, exact.storage_bytes);
	while lo < hi {
		let mid = usize::midpoint(lo, hi);
		let probe = InterpreterLimits {
			storage_bytes: mid,
			..exact
		};
		match selected.run(&mut Recorder::default(), &inputs, probe, Some(observe_pair)) {
			Ok(_) => hi = mid,
			Err(error) => {
				verify_true!(matches!(error.cause, vm::RuntimeCause::StorageLimit))?;
				lo = mid.checked_add(1).or_fail()?;
			}
		}
	}
	let at_limit = InterpreterLimits {
		storage_bytes: hi,
		..exact
	};
	// Admission observes source gates on every visit. Only H needs an
	// active gate profile, and the signed product is bound again at replay.
	let mut gates = vec![];
	let mut profiles = vec![];
	let mut wires = vec![];
	let mut closed = selected.close(
		at_limit,
		peak,
		Recorder::MATRIX,
		Some(observe_pair),
		|event| {
			match event {
				AdmissionEvent::Builtin { count, request } => gates.push((
					request.gate,
					count,
					request.controls.to_vec(),
					request.targets.to_vec(),
				)),
				AdmissionEvent::Operand { base, width } => wires.push((base, width)),
				AdmissionEvent::Profile(ProfileOperation::Gate(gate, signs)) => {
					profiles.push((gate, signs.count()));
				}
				_ => {}
			}
			Continue(())
		},
	)?;
	let negative = |qubit| {
		vec![vm::QuantumControl {
			qubit,
			positive: false,
		}]
	};
	verify_eq!(
		gates,
		[
			(GateKind::H, 1, vec![], vec![0]),
			(GateKind::X, 1, negative(1), vec![0]),
			(GateKind::Z, 1, negative(1), vec![0]),
			(GateKind::X, 1, negative(0), vec![1]),
			(GateKind::Z, 1, negative(0), vec![1]),
		]
	)?;
	verify_eq!(wires, [(1, 1), (0, 1), (0, 1), (1, 1)])?;
	verify_eq!(profiles, [(GateKind::H, 0)])?;
	verify_eq!(closed.dispatch().matrices().len(), 0)?;
	verify_eq!(closed.dispatch().output(), &total)?;
	verify_eq!(
		(closed.retained_bytes(), closed.peak_bytes()),
		(retained, peak)
	)?;
	verify_eq!(selected.closed_physical(&closed)?.count(), 1)?;
	let one_short = InterpreterLimits {
		storage_bytes: hi.checked_sub(1).or_fail()?,
		..exact
	};
	let denied = admit(one_short, peak).err().or_fail()?;
	verify_true!(matches!(denied.cause, vm::RuntimeCause::StorageLimit))?;
	for _ in 0..2 {
		let mut backend = Recorder {
			events: Vec::with_capacity(3),
			..Default::default()
		};
		let mut result = None;
		let replay = allocation_counter::measure(|| {
			result = Some(selected.replay(&mut closed, &mut backend));
		});
		result.or_fail()??;
		verify_eq!(backend.events, ["gate", "1→0", "0→1"])?;
		verify_eq!(replay.count_total, 0)?;
	}
	for steps in 0..=total.steps {
		let limits = InterpreterLimits {
			steps,
			..Default::default()
		};
		let (mut before, mut after) = (Recorder::default(), Recorder::default());
		let old = direct::run_prepared(runnable, &source, &mut before, &inputs, limits);
		let new = selected.run(&mut after, &inputs, limits, Some(observe_pair));
		let admission = admit(limits, peak);
		let expected = match before.events.len() {
			0 => vec![],
			1 | 2 => vec!["gate"],
			3 | 4 => vec!["gate", "1→0"],
			5 => vec!["gate", "1→0", "0→1"],
			_ => return fail!("unexpected source event"),
		};
		verify_eq!(after.events, expected)?;
		if steps == total.steps {
			verify_eq!(old?, new?)?;
			verify_eq!(admission?.dispatch().output(), &total)?;
		} else {
			let old = old.err().or_fail()?;
			let denied = admission.err().or_fail()?;
			verify_true!(matches!(denied.cause, vm::RuntimeCause::StepLimit))?;
			verify_eq!(
				(
					denied.block,
					denied.instruction,
					&denied.span,
					&denied.context
				),
				(old.block, old.instruction, &old.span, &old.context)
			)?;
			let new = new.err().or_fail()?;
			verify_true!(matches!(new.cause, vm::RuntimeCause::StepLimit))?;
			verify_eq!(
				(old.block, old.instruction, old.span),
				(new.block, new.instruction, new.span)
			)?;
		}
	}
	Ok(())
}

mod columns;

#[gtest]
fn a_shared_procedure_binds_controlled_phases_once_per_visit_even_at_zero() -> Result<()> {
	use quest_language::{classical::ScalarValue, quantum::ControlState::Zero};
	let input = compile(
		"gate turn(t) a { gphase(t); rz(t) a; }
		def pulse(qubit a, qubit b, int n, float[64] t) {
			negctrl @ x a,b; negctrl @ z a,b; pow(n) @ negctrl @ turn(t) a,b;
		}
		qubit[2] q; pulse(q[1],q[0],0,-0.0); pulse(q[0],q[1],-65,0.375);
		output bool ready = true;",
	)?;
	let source = dispatch(&input)?;
	let options = options(2)?;
	let target = input.publication(&path(&input))?.publish_target(
		&options,
		&source,
		&BudgetLedger::new(options.limits()),
	)?;
	verify_eq!(target.fused_window_count(), 1)?;
	let selected = target.structured().or_fail()?;
	let limits = InterpreterLimits::default();
	let mut calls = vec![];
	let mut values = vec![];
	let mut closed = selected.close(
		limits,
		usize::MAX,
		Recorder::MATRIX,
		Some(observe_pair),
		|event| {
			match event {
				AdmissionEvent::Call {
					count,
					adjoint,
					controls,
				} => {
					calls.push((count, adjoint, controls.to_vec()));
				}
				AdmissionEvent::Actual(t) => values.push(("actual", t.to_bits())),
				AdmissionEvent::Phase(t) => values.push(("phase", t.to_bits())),
				AdmissionEvent::GateAngle(t) => values.push(("rz", t.to_bits())),
				_ => {}
			}
			Continue(())
		},
	)?;
	verify_eq!(calls, [(0, false, vec![Zero]), (65, true, vec![Zero])])?;
	verify_eq!(
		values,
		[-0.0_f64, 0.375]
			.into_iter()
			.flat_map(|t| ["actual", "phase", "rz"].map(|name| (name, t.to_bits())))
			.collect::<Vec<_>>()
	)?;
	verify_eq!(
		closed.dispatch().output().outputs.get("ready"),
		Some(&vm::ClassicalValue::Scalar(ScalarValue::boolean(true)))
	)?;
	let mut recorder = Recorder::default();
	selected.replay(&mut closed, &mut recorder)?;
	let (products, gates) = recorder.events.split_at_checked(2).or_fail()?;
	verify_eq!(products, &["1→0", "0→1"])?;
	verify_eq!(gates, &["gate"; 130])
}

#[gtest]
fn stopping_observation_before_a_product_preserves_the_first_source_failure() -> Result<()> {
	let text = "def pair(qubit a, qubit b) { negctrl @ x a,b; negctrl @ z a,b; }
		def pick(qubit[2] a, int i, int j) { pow(0) @ cx a[i],a[j]; }
		qubit[2] q; pair(q[1],q[0]); pick(q,1,2); pick(q,0,0);";
	let input = compile(text)?;
	let source = dispatch(&input)?;
	let options = options(2)?;
	let target = input.publication(&path(&input))?.publish_target(
		&options,
		&source,
		&BudgetLedger::new(options.limits()),
	)?;
	verify_eq!(target.fused_window_count(), 1)?;
	let selected = target.structured().or_fail()?;
	let limits = InterpreterLimits::default();
	let expected = source
		.close(limits, usize::MAX, Recorder::MATRIX, |_| {})
		.err()
		.or_fail()?;
	let mut seen = 0usize;
	let denied = selected
		.close(
			limits,
			usize::MAX,
			Recorder::MATRIX,
			Some(observe_pair),
			|_| {
				seen = seen.saturating_add(1);
				Break(())
			},
		)
		.err()
		.or_fail()?;
	verify_eq!(seen, 1)?;
	verify_true!(matches!(
		denied.cause,
		vm::RuntimeCause::Value(quest_language::classical::ValueError::Index {
			index: 2,
			length: 2
		})
	))?;
	verify_eq!(
		denied.span.or_fail()?.range().start,
		text.find("pow(0)").or_fail()?
	)?;
	verify_eq!(denied.context.len(), 2)?;
	verify_eq!(
		(denied.block, denied.instruction, denied.context),
		(expected.block, expected.instruction, expected.context)
	)
}

#[gtest]
fn unreachable_products_need_no_handler_and_a_dynamic_entry_still_dispatches() -> Result<()> {
	use quest_language::classical::{FloatWidth, ScalarValue};
	let input =
		compile("def unused(qubit a) { x a; z a; } input float[64] theta; qubit q; rz(theta) q;")?;
	let source = dispatch(&input)?;
	let opts = options(1)?;
	let target = input.publication(&path(&input))?.publish_target(
		&opts,
		&source,
		&BudgetLedger::new(opts.limits()),
	)?;
	verify_eq!(target.fused_window_count(), 1)?;
	let selected = target.structured().or_fail()?;
	verify_eq!(selected.physical().count(), 0)?;
	verify_eq!(selected.dispatch().gates().count(), 0)?;
	let mut args = RunInputs::default();
	args.insert(
		"theta",
		vm::ClassicalValue::Scalar(ScalarValue::floating(FloatWidth::F64, 0.25)?),
	)?;
	let mut backend = Recorder::default();
	selected.run(&mut backend, &args, InterpreterLimits::default(), None)?;
	let absent = None::<fn(&mut Recorder, super::replay::Visit<'_>) -> io::Result<()>>;
	let limits = InterpreterLimits::default();
	let denied = selected
		.close(limits, usize::MAX, Recorder::MATRIX, absent, |_| {
			Continue(())
		})
		.err()
		.or_fail()?;
	verify_true!(matches!(
		denied.cause,
		vm::RuntimeCause::Unsupported("collective runtime inputs")
	))?;
	let (bound, _) = input.specialize(
		&args,
		true,
		quest_language::semantic::CompileLimits::default(),
	)?;
	let sealed = bound.publication(&path(&bound))?.publish_target(
		&opts,
		&dispatch(&bound)?,
		&BudgetLedger::new(opts.limits()),
	)?;
	verify_eq!(sealed.fused_window_count(), 1)?;
	let ready = sealed.structured().or_fail()?;
	let mut proof = ready.close(limits, usize::MAX, Recorder::MATRIX, absent, |_| {
		Continue(())
	})?;
	verify_eq!(ready.closed_physical(&proof)?.count(), 0)?;
	let mut replayed = Recorder::default();
	ready.replay(&mut proof, &mut replayed)?;
	verify_eq!(replayed.events, ["gate"])?;
	verify_eq!(backend.events, ["gate"])
}

#[gtest]
fn native_charge_and_product_identity_are_local_to_each_publication() -> Result<()> {
	use crate::{BoundGate, MatrixPolicy, ProgramBuilder};
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	let q = builder.qubit(0)?;
	builder.numerical(BoundGate::X.matrix(MatrixPolicy::default())?, &[q], &[])?;
	builder.gate(Gate::X, &[q], &[])?;
	builder.gate(Gate::Z, &[q], &[])?;
	let (input, origin) = ProgramBuilder::checked_region(builder.finish()?.bind(&[])?)?;
	let options = options(1)?;
	let source = dispatch(&input)?;
	let path = path(&input);
	let published = input.publication(&path)?.whole(&origin)?;
	let ledger = BudgetLedger::new(options.limits());
	let first = published.publish_target(&options, &source, &ledger)?;
	let initial = ledger.usage().retained_bytes;
	let second = published.publish_target(&options, &source, &ledger)?;
	verify_ne!(first.snapshot_id(), second.snapshot_id())?;
	let a = first.structured().or_fail()?;
	let b = second.structured().or_fail()?;
	verify_ne!(
		a.physical().next().or_fail()?.id,
		b.physical().next().or_fail()?.id
	)?;
	verify_eq!(a.additional_bytes(), b.additional_bytes())?;
	for (plan, wrong) in [(a, b), (b, a)] {
		let mut observed = Recorder::default();
		let handler = |backend: &mut Recorder, _: super::replay::Visit<'_>| {
			backend.events.push("product");
			Ok(())
		};
		plan.run(
			&mut observed,
			&RunInputs::default(),
			InterpreterLimits::default(),
			Some(handler),
		)?;
		verify_eq!(observed.events, ["capture zero", "product"])?;
		let limits = InterpreterLimits::default();
		let no_matrix = plan
			.close(
				limits,
				usize::MAX,
				None::<vm::MatrixHandler<Recorder>>,
				Some(handler),
				|_| Continue(()),
			)
			.err()
			.or_fail()?;
		verify_true!(matches!(
			no_matrix.cause,
			vm::RuntimeCause::Unsupported("matrix")
		))?;
		let no_product = plan
			.close(
				limits,
				usize::MAX,
				Recorder::MATRIX,
				None::<fn(&mut Recorder, super::replay::Visit<'_>) -> io::Result<()>>,
				|_| Continue(()),
			)
			.err()
			.or_fail()?;
		verify_true!(matches!(
			no_product.cause,
			vm::RuntimeCause::Unsupported("target operation handler")
		))?;
		let mut proof = plan.close(limits, usize::MAX, Recorder::MATRIX, Some(handler), |_| {
			Continue(())
		})?;
		verify_eq!(proof.dispatch().matrices().len(), 1)?;
		verify_eq!(plan.closed_physical(&proof)?.count(), 1)?;
		let mut backend = Recorder::default();
		verify_true!(wrong.replay(&mut proof, &mut backend).is_err())?;
		verify_true!(backend.events.is_empty())?;
		plan.replay(&mut proof, &mut backend)?;
		verify_eq!(backend.events, observed.events)?;
	}
	drop(first);
	verify_eq!(ledger.usage().retained_bytes, initial)?;
	drop(second);
	verify_eq!(ledger.usage().retained_bytes, 0)
}

#[gtest]
fn exact_cleanup_uses_post_edit_steps_and_one_short_dispatch_restores_the_source() -> Result<()> {
	use crate::{OptimizationLimits, PassClaim, TerminalStatus};
	let input = compile("qubit[2] q; h q[1]; h q[1]; barrier q; x q[0]; z q[0]; reset q[1];")?;
	let options = options(2)?;
	let source = dispatch(&input)?;
	let path = path(&input);
	let publication = input.publication(&path)?;
	let ledger = BudgetLedger::new(options.limits());
	let target = publication.publish_target(&options, &source, &ledger)?;
	verify_eq!(target.fused_window_count(), 1)?;
	verify_eq!(target.report().admitted(), 1)?;
	let selected = target.structured().or_fail()?;
	let bytes = selected
		.additional_bytes()
		.checked_add(selected.dispatch().program_bytes())
		.or_fail()?
		.checked_add(selected.dispatch().retained_bytes())
		.or_fail()?;
	verify_eq!(u64::try_from(bytes)?, ledger.usage().retained_bytes)?;
	let mut before = Recorder::default();
	let limits = InterpreterLimits::default();
	let args = RunInputs::default();
	let baseline = direct::run_prepared(
		input.verified().runnable().or_fail()?,
		&source,
		&mut before,
		&args,
		limits,
	)?;
	let mut after = Recorder::default();
	let result = selected.run(
		&mut after,
		&args,
		limits,
		Some(|backend, _| {
			backend.events.push("product");
			Ok(())
		}),
	)?;
	verify_eq!(after.events, ["barrier", "product", "reset"])?;
	verify_eq!(result.steps.checked_add(4), Some(baseline.steps))?;
	verify_eq!(result.completed_resets, 1)?;
	let usage = ledger.usage();
	drop(target);
	verify_eq!(ledger.usage().retained_bytes, 0)?;

	for work in [usage.work, usage.work.checked_sub(1).or_fail()?] {
		let opts = options
			.clone()
			.with_limits(OptimizationLimits::new(work, options.limits().max_bytes())?);
		let ledger = BudgetLedger::new(opts.limits());
		let target = publication.publish_target(&opts, &source, &ledger)?;
		verify_le!(target.budget().work, work)?;
		if work == usage.work {
			verify_eq!(target.report().status(), TerminalStatus::Complete)?;
			verify_eq!(target.fused_window_count(), 1)?;
		} else {
			verify_eq!(target.report().status(), TerminalStatus::WorkLimit)?;
			verify_eq!(target.claim().kind(), PassClaim::Unchanged)?;
			verify_eq!(target.fused_window_count(), 0)?;
			verify_eq!(target.report().admitted(), 0)?;
			let mut backend = Recorder::default();
			let selected = target.structured().or_fail()?;
			verify_eq!(
				selected.dispatch().gates().next().or_fail()?.0,
				source.gates().next().or_fail()?.0
			)?;
			verify_eq!(selected.run(&mut backend, &args, limits, None)?, baseline)?;
			verify_eq!(backend.events, before.events)?;
		}
		drop(target);
		verify_eq!(ledger.usage().retained_bytes, 0)?;
	}
	Ok(())
}

#[gtest]
fn finite_calls_charge_the_caller_once_then_resume_at_the_walkers_cumulative_steps() -> Result<()> {
	use super::finite::{Debits, StepLimit};
	use crate::{Routine, Unitary};
	use quest_language::{
		routine::inspect,
		semantic::CompileLimits,
		vm::direct::prepared::{PreparedInvocations, Progress},
	};
	let mut b = QuantumRegionBuilder::new(1, 0)?;
	b.gate(Gate::H, &[b.qubit(0)?], &[])?;
	let h = Routine::<Unitary>::from_region(&b.finish()?, CompileLimits::default())?;
	let caller = QuantumRegionBuilder::new(1, 0)?.finish()?;
	for repeat in [0, 1, 4] {
		let call = inspect::bind(
			&caller,
			h.repeat(repeat)?,
			&[caller.qubit(0)?],
			&[],
			&[],
			&[],
		)?;
		let mut plan = PreparedInvocations::new([&call].into_iter(), usize::MAX)?;
		let site = plan.sites().next().or_fail()?;
		let progress = |steps| Progress {
			steps,
			instruction: 0,
			span: None,
			context: &[],
			completed_measurements: 0,
			completed_resets: 0,
		};
		// Entry, first block, one allocated qubit, then the caller instruction.
		let baseline = plan
			.check(site, progress(4), InterpreterLimits::default())?
			.steps();
		let expected = baseline.checked_add(1).or_fail()?;
		for limit in 0..=expected {
			let mut backend = Recorder::default();
			let result = (|| -> Result<usize> {
				let mut steps = Debits::new(1, 0)?.start(limit)?;
				steps.call(|used| -> Result<_> {
					let total = plan.run(
						site,
						progress(used),
						InterpreterLimits {
							steps: limit,
							..Default::default()
						},
						&mut backend,
					)?;
					Ok(((), total))
				})?;
				Ok(steps.finish()?)
			})();
			if limit == expected {
				verify_eq!(result?, expected)?;
				verify_eq!(backend.events.len(), repeat)?;
			} else {
				verify_true!(result.is_err())?;
			}
		}
		let start = Debits::new(1, 0)?.start(2);
		verify_true!(matches!(start, Err(StepLimit)))?;
	}
	Ok(())
}

#[gtest]
fn target_run_admits_the_complete_scratch_before_any_backend_effect() -> Result<()> {
	let input = compile("qubit q; reset q; x q; z q;")?;
	let options = options(1)?;
	let source = dispatch(&input)?;
	let path = path(&input);
	let publication = input.publication(&path)?;
	let target =
		publication.publish_target(&options, &source, &BudgetLedger::new(options.limits()))?;
	verify_eq!(target.fused_window_count(), 1)?;
	verify_false!(target.requires_density_matrix())?;
	let selected = target.structured().or_fail()?;
	let probe = |storage_bytes| -> Result<bool> {
		let mut recorder = Recorder::default();
		let limits = InterpreterLimits {
			storage_bytes,
			..Default::default()
		};
		let result = selected.run(
			&mut recorder,
			&RunInputs::default(),
			limits,
			Some(|backend, _| {
				backend.events.push("product");
				Ok(())
			}),
		);
		if let Err(error) = result {
			verify_true!(matches!(error.cause, vm::RuntimeCause::StorageLimit))?;
			verify_true!(recorder.events.is_empty())?;
			return Ok(false);
		}
		verify_eq!(recorder.events, ["reset", "product"])?;
		Ok(true)
	};
	let (mut lo, mut hi) = (0, InterpreterLimits::default().storage_bytes);
	while lo < hi {
		let mid = usize::midpoint(lo, hi);
		if probe(mid)? {
			hi = mid;
		} else {
			lo = mid.checked_add(1).or_fail()?;
		}
	}
	verify_true!(probe(hi)?)?;
	verify_false!(probe(hi.checked_sub(1).or_fail()?)?)?;
	let ledger = BudgetLedger::new(crate::OptimizationLimits::new(
		options.limits().max_work(),
		1,
	)?);
	verify_true!(
		publication
			.publish_target(&options, &source, &ledger)
			.is_err()
	)?;
	verify_eq!(ledger.usage().retained_bytes, 0)
}

#[gtest]
fn empty_parameterized_and_fused_schedules_preserve_full_source_thresholds() -> Result<()> {
	use super::finite::{Debits, Step};
	for count in [0, 1, 2] {
		let mut b = QuantumRegionBuilder::new(1, 0)?;
		let q = b.qubit(0)?;
		if count > 0 {
			b.gate(Gate::Rx(crate::Angle::radians(0.5)?), &[q], &[])?;
		}
		if count > 1 {
			b.gate(Gate::Z, &[q], &[])?;
		}
		let region = b.finish()?.bind(&[])?.optimize_for(options(1)?.target())?;
		let target = TargetProgram::from(region);
		verify_eq!(target.fused_window_count(), usize::from(count == 2))?;
		verify_false!(target.requires_density_matrix())?;
		let schedule = target.finite().or_fail()?;
		let original = super::super::compile_target_instructions(1, 0, schedule.instructions)?;
		let mut debits = Debits::new(1, 0)?;
		for item in schedule.instructions {
			debits.include(item.operation())?;
		}
		let expected = match count {
			0 => 4,
			1 => 7,
			_ => 6,
		};
		for steps in 0..=expected {
			let limits = InterpreterLimits {
				steps,
				..Default::default()
			};
			let mut backend = Recorder::default();
			let old = vm::Interpreter::new(limits).run_prepared(
				&original.ssa,
				&original.dispatch,
				&mut backend,
				&RunInputs::default(),
				&original.captures,
			);
			let mut events = Vec::new();
			let new = (|| {
				let mut counter = debits.start(steps)?;
				if count > 0 {
					counter.charge(Step::Primitive)?;
					events.push(if count == 1 { "gate" } else { "matrix" });
				}
				counter.finish()
			})();
			verify_eq!(events, backend.events)?;
			if steps == expected {
				verify_eq!(new?, old?.steps)?;
			} else {
				verify_true!(matches!(
					old.err().or_fail()?.cause,
					vm::RuntimeCause::StepLimit
				))?;
				verify_true!(new.is_err())?;
			}
		}
	}
	Ok(())
}
