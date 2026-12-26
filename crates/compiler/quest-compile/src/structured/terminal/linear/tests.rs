use super::Graph;
use crate::{
	BudgetLedger, Constructed, CostProfile, DeploymentKind, DeploymentSnapshot, OptimizationTarget,
	OptimizerSnapshot, PassClaim, Program, TargetOptions, TerminalStatus,
};
use googletest::prelude::*;
use quest_language::{
	semantic::CompileLimits,
	ssa::linear::InstructionKind as K,
	vm::{
		GateRequest, OracleHandler, QuantumBackend, RunInputs,
		linear::{Interpreter, prepare_dispatch},
	},
};
use std::io;

fn compile(text: &str, ledger: &BudgetLedger) -> Result<Graph> {
	let limits = CompileLimits::default();
	let source = Program::<Constructed>::parse(text, "terminal.qasm")?.verify()?;
	let program = source.ssa().clone().into_linear(limits)?.verify(limits)?;
	Ok(Graph::admit(program, source.oracle_bank().clone(), ledger)?)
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

#[derive(Default)]
struct Calls(Vec<(usize, Vec<usize>)>);

impl QuantumBackend for Calls {
	type Error = io::Error;
	const ORACLE: Option<OracleHandler<Self>> = Some(|backend, call| {
		if call.adjoint || !call.controls.is_empty() {
			return Err(io::Error::other("unexpected outer modifier"));
		}
		backend.0.push((call.capture, call.targets.to_vec()));
		Ok(())
	});
	fn apply_gate(&mut self, _: GateRequest<'_>) -> io::Result<()> {
		Err(io::Error::other("unexpected gate"))
	}
	fn measure(&mut self, _: usize) -> io::Result<bool> {
		Err(io::Error::other("unexpected measurement"))
	}
	fn reset(&mut self, _: usize) -> io::Result<()> {
		Err(io::Error::other("unexpected reset"))
	}
	fn barrier(&mut self, _: &[usize]) -> io::Result<()> {
		Ok(())
	}
}

#[gtest]
fn fused_call_keeps_the_signed_control_first_and_reports_both_results() -> Result<()> {
	let opts = options(3)?;
	let ledger = BudgetLedger::new(opts.limits());
	let source = compile(
		"qubit[3] q; negctrl @ x q[2],q[0]; negctrl @ z q[2],q[0];",
		&ledger,
	)?;
	let snapshot = source.program.snapshot();
	let block = source.program.blocks().first().or_fail()?;
	let originals = block
		.instructions
		.iter()
		.enumerate()
		.filter(|(_, op)| matches!(op.kind, K::Gate { .. }))
		.map(|(index, op)| (block.id, index, op.span))
		.collect::<Vec<_>>();
	let slot = source.program.slots().first().or_fail()?.id;
	let (target, report) = source.fuse(&[], &opts, &ledger, 0)?;
	verify_eq!(report.status, TerminalStatus::Complete)?;
	verify_eq!(
		report.claim.input(),
		OptimizerSnapshot::Structured(snapshot)
	)?;
	verify_eq!(
		report.claim.output(),
		OptimizerSnapshot::Structured(target.program.snapshot())
	)?;
	verify_eq!(report.claim.kind(), PassClaim::NumericalRounding)?;
	let [fusion] = report.rewrites.as_slice() else {
		return fail!("expected one fused call");
	};
	verify_eq!(
		fusion
			.inputs
			.iter()
			.map(|i| (i.block, i.instruction, i.span))
			.collect::<Vec<_>>(),
		originals
	)?;
	verify_eq!(&fusion.interface, &[(slot, 2), (slot, 0)])?;
	let call = target
		.program
		.blocks()
		.first()
		.or_fail()?
		.instructions
		.iter()
		.find(|i| matches!(i.kind, K::Call { .. }))
		.or_fail()?;
	verify_eq!(fusion.outputs.len(), 2)?;
	verify_eq!(
		&fusion.outputs,
		&call.linear_definitions().collect::<Vec<_>>()
	)?;
	let fragment = target.bank.get(&fusion.capture).or_fail()?;
	let [
		crate::Operation::Numerical {
			matrix,
			targets,
			controls,
		},
	] = fragment.operations()
	else {
		return fail!("expected Z X on the negative control sector");
	};
	verify_eq!(targets.first().or_fail()?.index(), 1)?;
	verify_eq!(controls.first().or_fail()?.qubit().index(), 0)?;
	verify_eq!(
		controls.first().or_fail()?.state(),
		crate::ControlState::Zero
	)?;
	for (row, column, value) in [(0, 0, 0.0), (1, 0, -1.0), (0, 1, 1.0), (1, 1, 0.0)] {
		verify_eq!(
			matrix.view()[(row, column)],
			num_complex::Complex64::new(value, 0.0)
		)?;
	}
	let prepared = prepare_dispatch(
		&target.program,
		&[],
		quest_language::vm::InterpreterLimits::default(),
	)?;
	let mut backend = Calls::default();
	Interpreter::default().run_prepared(
		&target.program,
		&prepared,
		&mut backend,
		&RunInputs::default(),
		&[],
	)?;
	verify_eq!(backend.0, vec![(fusion.capture, vec![2, 0])])?;
	verify_true!(
		target
			.program
			.clone()
			.into_unverified()
			.verify(CompileLimits::default())
			.is_err()
	)?;
	drop(target);
	verify_eq!(ledger.usage().retained_bytes, 0)
}

#[gtest]
fn an_open_checked_take_prevents_an_unrelated_window_from_becoming_a_call() -> Result<()> {
	let opts = options(3)?;
	let ledger = BudgetLedger::new(opts.limits());
	let source = compile(
		"qubit[2] q; qubit a; input int i; x q[i]; h a; x a;",
		&ledger,
	)?;
	let mut raw = source.program.into_unverified();
	let ops = &mut raw.blocks.first_mut().or_fail()?.instructions;
	// Keep the checked group open until both independent gates have run.
	let first = ops
		.iter()
		.position(|op| matches!(op.kind, K::Gate { .. }))
		.or_fail()?;
	let last = ops
		.iter()
		.rposition(|op| matches!(op.kind, K::Gate { .. }))
		.or_fail()?;
	ops.get_mut(first..=last).or_fail()?.rotate_left(2);
	let graph = Graph::admit(raw.verify(CompileLimits::default())?, source.bank, &ledger)?;
	let snapshot = graph.program.snapshot();
	let (target, report) = graph.fuse(&[], &opts, &ledger, 0)?;
	verify_eq!(report.status, TerminalStatus::Complete)?;
	verify_eq!(report.fusion, None)?;
	verify_eq!(target.program.snapshot(), snapshot)?;
	verify_true!(target.bank.is_empty())
}

#[gtest]
fn request_limits_cover_two_bodies_and_their_reports_until_publication() -> Result<()> {
	use crate::OptimizationLimits;
	let run = |limits| -> Result<_> {
		let opts = options(1)?.with_limits(limits);
		let ledger = BudgetLedger::new(opts.limits());
		let source = compile("qubit q; h q; x q; barrier q; x q; z q;", &ledger)?;
		let snapshot = source.program.snapshot();
		let before = ledger.usage();
		let (target, report) = source.fuse(&[], &opts, &ledger, 0)?;
		let usage = ledger.usage();
		verify_eq!(target.bank.len(), report.rewrites.len())?;
		if report.status == TerminalStatus::Complete {
			verify_eq!(report.rewrites.len(), 2)?;
			verify_ne!(target.program.snapshot(), snapshot)?;
			verify_gt!(usage.retained_bytes, before.retained_bytes)?;
		} else {
			verify_eq!(report.claim.kind(), PassClaim::Unchanged)?;
			verify_eq!(target.program.snapshot(), snapshot)?;
			verify_true!(target.bank.is_empty())?;
			verify_eq!(usage.retained_bytes, before.retained_bytes)?;
		}
		drop(target);
		verify_eq!(ledger.usage().retained_bytes, 0)?;
		verify_eq!(ledger.usage().work, usage.work)?;
		Ok((report.status, usage))
	};
	let (status, usage) = run(OptimizationLimits::default())?;
	verify_eq!(status, TerminalStatus::Complete)?;
	verify_eq!(
		run(OptimizationLimits::new(usage.work, usage.peak_bytes)?)?,
		(status, usage)
	)?;
	verify_eq!(
		run(OptimizationLimits::new(
			usage.work.saturating_sub(1),
			usage.peak_bytes
		)?)?
		.0,
		TerminalStatus::WorkLimit
	)?;
	verify_eq!(
		run(OptimizationLimits::new(
			usage.work,
			usage.peak_bytes.saturating_sub(1)
		)?)?
		.0,
		TerminalStatus::StorageLimit
	)
}

#[gtest]
fn structural_scoring_never_spends_numerical_search_work() -> Result<()> {
	let target =
		OptimizationTarget::once(options(1)?.target().deployment(), CostProfile::CliffordTV2)?;
	let opts = TargetOptions::default_for(target);
	let ledger = BudgetLedger::new(opts.limits());
	let source = compile("qubit q; h q; x q;", &ledger)?;
	let before = ledger.usage();
	let (target, report) = source.fuse(&[], &opts, &ledger, 0)?;
	verify_eq!(report.status, TerminalStatus::Complete)?;
	verify_eq!(report.fusion, None)?;
	verify_true!(target.bank.is_empty())?;
	verify_eq!(before, ledger.usage())
}

#[gtest]
fn a_bound_rotation_can_fuse_without_replacing_an_existing_oracle() -> Result<()> {
	use quest_language::{
		GateKind,
		classical::{FloatWidth, ScalarValue},
		semantic::builder::Builder,
	};
	let limits = CompileLimits::default();
	let mut builder = Builder::new()?;
	let oracle = builder.oracle("prior", 1, 3)?;
	let q = builder.qubit("q", 1)?;
	builder.call_gate(&oracle, &[], std::slice::from_ref(&q), &[])?;
	builder.gate(
		GateKind::Rx,
		&[builder.capture(0)?],
		std::slice::from_ref(&q),
	)?;
	builder.gate(GateKind::X, &[], &[q])?;
	let graph = builder
		.finish(limits)?
		.into_ssa()?
		.into_linear(limits)?
		.verify(limits)?;
	let mut body = crate::QuantumRegionBuilder::new(1, 0)?;
	body.gate(crate::Gate::H, &[body.qubit(0)?], &[])?;
	let prior = crate::OracleFragment::from_program(
		body.finish()?.bind(&[])?,
		1e-10,
		crate::MatrixPolicy::default(),
	)?;
	let opts = options(1)?;
	let ledger = BudgetLedger::new(opts.limits());
	let source = Graph::admit(graph, [(3, prior)].into(), &ledger)?;
	let captures = [ScalarValue::floating(FloatWidth::F64, 0.125)?];
	let (target, report) = source.fuse(&captures, &opts, &ledger, 0)?;
	verify_eq!(report.rewrites.len(), 1)?;
	verify_eq!(target.bank.len(), 2)?;
	verify_eq!(report.rewrites.first().or_fail()?.capture, 4)?;
	let mut backend = Calls::default();
	Interpreter::default().run(
		&target.program,
		&mut backend,
		&RunInputs::default(),
		&captures,
	)?;
	verify_eq!(backend.0, vec![(3, vec![0]), (4, vec![0])])
}
