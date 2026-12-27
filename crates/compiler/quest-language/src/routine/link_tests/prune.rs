//! Exercise pruning at the checked publication and coherent caller boundary.
use crate::{
	GateKind, Routine, SourceId, SourceSnapshot, Unitary,
	classical::{FloatWidth, ScalarValue, ValueError},
	routine::{
		Kind,
		link::{Import, link},
	},
	semantic::{CompileLimits, linked},
	ssa::{BlockHandle, InstructionKind, Terminator, VerifiedRoutineProgram},
	syntax::parse_source,
	vm::{
		ClassicalValue, GateRequest, InterpreterLimits, QuantumBackend, QuantumControl, RunInputs,
		RuntimeCause, RuntimeError, direct,
	},
};
use googletest::prelude::*;
use std::io;

fn compile(text: &str) -> Result<VerifiedRoutineProgram> {
	let source = SourceSnapshot::new(SourceId::new(42), "pruning", text);
	Ok(linked(&parse_source(&source)?, CompileLimits::default())?)
}

fn branch(program: &VerifiedRoutineProgram) -> Result<BlockHandle> {
	let block = program
		.program()
		.blocks
		.iter()
		.find(|b| matches!(b.terminator, Some(Terminator::Branch { .. })))
		.or_fail()?;
	program.block_handle(block.id).or_fail()
}

#[derive(Debug, PartialEq)]
enum Event {
	Gate(GateKind, Vec<f64>, Vec<usize>, Vec<QuantumControl>, bool),
	Matrix(usize, Vec<usize>, Vec<QuantumControl>, bool),
	Measurement(usize),
	Reset(usize),
}

#[derive(Default)]
struct Trace(Vec<Event>);
impl QuantumBackend for Trace {
	type Error = io::Error;
	const MATRIX: Option<crate::vm::MatrixHandler<Self>> = Some(|trace, request| {
		trace.0.push(Event::Matrix(
			request.capture,
			request.targets.to_vec(),
			request.controls.to_vec(),
			request.adjoint,
		));
		Ok(())
	});
	fn apply_gate(&mut self, gate: GateRequest<'_>) -> io::Result<()> {
		self.0.push(Event::Gate(
			gate.gate,
			gate.parameters.to_vec(),
			gate.targets.to_vec(),
			gate.controls.to_vec(),
			gate.inverse,
		));
		Ok(())
	}
	fn measure(&mut self, qubit: usize) -> io::Result<bool> {
		self.0.push(Event::Measurement(qubit));
		Ok(false)
	}
	fn reset(&mut self, qubit: usize) -> io::Result<()> {
		self.0.push(Event::Reset(qubit));
		Ok(())
	}
	fn barrier(&mut self, _: &[usize]) -> io::Result<()> {
		Err(io::Error::other("unexpected barrier"))
	}
}

fn inputs(theta: f64, skip: Option<bool>) -> Result<RunInputs> {
	let mut inputs = RunInputs::default();
	inputs.insert(
		"theta",
		ClassicalValue::Scalar(ScalarValue::floating(FloatWidth::F64, theta)?),
	)?;
	if let Some(value) = skip {
		inputs.insert("skip", ClassicalValue::Scalar(ScalarValue::boolean(value)))?;
	}
	Ok(inputs)
}

fn failure(
	program: &VerifiedRoutineProgram,
	inputs: &RunInputs,
) -> Result<RuntimeError<io::Error>> {
	let mut trace = Trace::default();
	let error = direct::run(
		program.runnable().or_fail()?,
		&mut trace,
		inputs,
		InterpreterLimits::default(),
	)
	.err()
	.or_fail()?;
	verify_true!(trace.0.is_empty())?;
	Ok(error)
}

const PAIR: &str = r"gate unused a { x a; }
    gate leaf(t) a { x a; rz(1.0 / t) a; }
    gate pair(t) a,b { ctrl @ leaf(t) a,b; negctrl @ leaf(t - 1.0) b,a; }
    qubit a; qubit b; input bool skip; input float theta; if (skip) { reset a; } inv @ pair(theta + 0.0) a,b;";

// Link the live pair after the caller's branch and local definitions.
// Both binding blocks must move when that branch and the unused locals go.
fn import_pair<K: Kind>(child: &Routine<K>) -> Result<VerifiedRoutineProgram> {
	let input = compile(PAIR)?;
	let mut table = input.program().clone();
	let import = table.routine_id(table.routines.len());
	let callee = table
		.blocks
		.iter_mut()
		.flat_map(|b| &mut b.instructions)
		.find_map(|item| match &mut item.kind {
			InstructionKind::Call { region, .. } => Some(region),
			_ => None,
		})
		.or_fail()?;
	*callee = import;
	Ok(link(
		&table,
		input.captures(),
		&[Import::new(import, child)],
		CompileLimits::default(),
	)?
	.verified()
	.clone())
}

fn linked_pair() -> Result<VerifiedRoutineProgram> {
	let library = compile(PAIR)?;
	let id = library
		.program()
		.routines
		.iter()
		.find(|row| row.name == "pair")
		.or_fail()?
		.id;
	import_pair(&Routine::<Unitary>::from_verified(&library, id)?)
}

#[gtest]
fn a_dead_branch_and_declaration_leave_the_last_binding_failure_at_its_source() -> Result<()> {
	let text = PAIR;
	let input = linked_pair()?;
	let before = failure(&input, &inputs(1.0, Some(false))?)?;
	verify_true!(input.reachable_reset())?;
	let output = input.prune(&[(branch(&input)?, false)], CompileLimits::default())?;
	verify_false!(output.reachable_reset())?;
	let after = failure(&output, &inputs(1.0, Some(false))?)?;
	verify_true!(matches!(
		after.cause,
		RuntimeCause::Value(ValueError::DivisionByZero)
	))?;
	verify_eq!(
		after.span.as_deref().or_fail()?.range().start,
		text.find("1.0 /").or_fail()?
	)?;
	verify_eq!(after.span, before.span)?;
	verify_eq!(after.instruction, before.instruction)?;
	let blocks = |error: &RuntimeError<io::Error>| {
		error
			.context
			.iter()
			.map(|c| c.block.index())
			.collect::<Vec<_>>()
	};
	verify_eq!(blocks(&after), blocks(&before))?;
	verify_eq!(after.context.len(), 3)
}

#[gtest]
fn removing_the_only_reset_drops_transitive_call_order_before_a_measurement() -> Result<()> {
	let input = compile(
		"def leaf(bool take, qubit q) { if (take) { reset q; } else { x q; } }
        def outer(qubit q) { leaf(false, q); }
        qubit q; outer(q); bit b = measure q;",
	)?;
	verify_true!(input.reachable_reset())?;
	let output = input.prune(&[(branch(&input)?, false)], CompileLimits::default())?;
	verify_false!(output.reachable_reset())?;
	let mut trace = Trace::default();
	direct::run(
		output.runnable().or_fail()?,
		&mut trace,
		&RunInputs::default(),
		InterpreterLimits::default(),
	)?;
	verify_eq!(
		trace.0,
		vec![
			Event::Gate(GateKind::X, vec![], vec![0], vec![], false),
			Event::Measurement(0)
		]
	)
}

#[gtest]
fn removing_only_a_definition_reissues_the_snapshot_once() -> Result<()> {
	let limits = CompileLimits::default();
	let original = super::calls(&[&[2], &[], &[]])?.verify(limits)?;
	let compact = original.prune(&[], limits)?;
	verify_ne!(compact.snapshot(), original.snapshot())?;
	verify_eq!(compact.call_frames(compact.program().entry), Some(2))?;
	verify_lt!(compact.retained_bytes(), original.retained_bytes())?;
	verify_eq!(compact.prune(&[], limits)?.snapshot(), compact.snapshot())
}

#[gtest]
fn a_zero_count_preserves_the_collision_only_call_and_checks_bounds_first() -> Result<()> {
	let input = compile(
		"gate forgotten a { h a; }
        gate child a,b { cx a,b; }
        gate collide(t) a { pow(0) @ child a[int(t)],a[int(t)-1]; }
        input float theta; qubit q; if (theta <= 0.0) { pow(0) @ collide(theta) q; }",
	)?;
	let output = input.prune(&[(branch(&input)?, true)], CompileLimits::default())?;
	verify_eq!(output.call_frames(output.program().entry), Some(3))?;
	verify_true!(matches!(
		failure(&output, &inputs(0.0, None)?)?.cause,
		RuntimeCause::Alias
	))?;
	verify_true!(matches!(
		failure(&output, &inputs(-1.0, None)?)?.cause,
		RuntimeCause::Value(ValueError::Index {
			index: -2,
			length: 1
		})
	))
}

#[gtest]
fn stale_or_ambiguous_selections_leave_the_original_branch_usable() -> Result<()> {
	let limits = CompileLimits::default();
	let input = compile(PAIR)?;
	let choice = branch(&input)?;
	let rechecked = input.program().clone().verify(limits)?;
	// A second publication of the same table has identical local IDs.
	verify_true!(rechecked.block(choice).is_none())?;
	verify_true!(rechecked.prune(&[(choice, true)], limits).is_err())?;
	verify_true!(
		input
			.prune(&[(choice, true), (choice, false)], limits)
			.is_err()
	)?;
	let changed = input.prune(&[(choice, false)], limits)?;
	verify_true!(changed.block(choice).is_none())?;
	verify_true!(input.block(choice).is_some())?;
	verify_true!(input.prune(&[(choice, true)], limits)?.reachable_reset())
}

#[gtest]
fn malformed_unused_declarations_cannot_reach_pruning() -> Result<()> {
	let input = compile(PAIR)?;
	let mut candidate = input.program().clone();
	let unused = candidate
		.routines
		.iter_mut()
		.find(|row| row.name == "unused")
		.or_fail()?;
	unused.parameters.clear();
	verify_true!(candidate.verify(CompileLimits::default()).is_err())
}

#[gtest]
fn a_million_repeats_need_the_same_pruning_limits_as_one() -> Result<()> {
	use crate::{
		diagnostic::ResourceKind,
		ssa::{RepeatCount, Repetition},
	};
	let limits = CompileLimits::default();
	let original = compile(PAIR)?;
	// Start with equally sized candidate copies. Cloning trims spare capacity.
	let once = original.program().clone().verify(limits)?;
	let mut changed = original.program().clone();
	let modifiers = changed
		.blocks
		.iter_mut()
		.flat_map(|b| &mut b.instructions)
		.find_map(|item| match &mut item.kind {
			InstructionKind::Call { modifiers, .. } => Some(modifiers),
			_ => None,
		})
		.or_fail()?;
	modifiers.repeat = Repetition::Fixed(RepeatCount::ONE.checked_mul(1_000_000)?);
	let million = changed.verify(limits)?;
	let programs = [&once, &million];
	for (resource, bound) in [
		(ResourceKind::CompileNodes, limits.nodes),
		(ResourceKind::StorageBytes, limits.storage_bytes),
	] {
		let at = |n| {
			if resource == ResourceKind::CompileNodes {
				CompileLimits { nodes: n, ..limits }
			} else {
				CompileLimits {
					storage_bytes: n,
					..limits
				}
			}
		};
		// Locate the admission boundary without depending on allocation layout.
		let selection = [(branch(&once)?, false)];
		let (mut short, mut exact) = (0usize, bound);
		while short.checked_add(1).or_fail()? < exact {
			let mid = usize::midpoint(short, exact);
			if once.prune(&selection, at(mid)).is_ok() {
				exact = mid;
			} else {
				short = mid;
			}
		}
		for program in programs {
			let selection = [(branch(program)?, false)];
			let error = program.prune(&selection, at(short)).err().or_fail()?;
			verify_eq!(error.resource.or_fail()?.resource, resource)?;
			verify_true!(program.reachable_reset())?;
			let compact = program.prune(&selection, at(exact))?;
			verify_false!(compact.reachable_reset())?;
		}
	}
	Ok(())
}

// At most eight ordered definitions. Each row's mask selects later children
// only, so shrinking cannot introduce recursion. An extra unused definition
// always forces an edit. Each coherent definition costs one compile block.
fn check_graph(masks: &[u8]) -> Result<()> {
	use crate::diagnostic::ResourceKind;
	let mut depths = [0usize; 8];
	depths[0] = 1;
	let mut rows = Vec::new();
	for (parent, mask) in masks.iter().enumerate() {
		let children = [1, 2, 4, 8, 16, 32, 64, 128]
			.into_iter()
			.enumerate()
			.take(masks.len())
			.filter_map(|(child, bit)| (child > parent && mask & bit != 0).then_some(child))
			.collect::<Vec<_>>();
		// Independent longest paths from entry in topological order.
		let depth = *depths.get(parent).or_fail()?;
		if depth != 0 {
			for &child in &children {
				let next = depths.get_mut(child).or_fail()?;
				*next = (*next).max(depth.checked_add(1).or_fail()?);
			}
		}
		rows.push(children);
	}
	rows.push(Vec::new());
	let limits = CompileLimits::default();
	let table = super::calls(&rows.iter().map(Vec::as_slice).collect::<Vec<_>>())?;
	let owner = table.verify(limits)?;
	let blocks = depths.iter().filter(|&&v| v > 0).count();
	let compact = owner.prune(&[], CompileLimits { blocks, ..limits })?;
	verify_ne!(compact.snapshot(), owner.snapshot())?;
	verify_eq!(
		compact.call_frames(compact.program().entry),
		depths.into_iter().max()
	)?;
	let error = owner
		.prune(
			&[],
			CompileLimits {
				blocks: blocks.checked_sub(1).or_fail()?,
				..limits
			},
		)
		.err()
		.or_fail()?;
	verify_eq!(
		error.resource.or_fail()?.resource,
		ResourceKind::CompileBlocks
	)
}

#[gtest]
fn shared_call_graphs_fit_exactly_one_block_per_referenced_definition() -> Result<()> {
	use proptest::test_runner::{TestCaseError, TestRunner};
	let cases = proptest::collection::vec(proptest::num::u8::ANY, 1..=8);
	TestRunner::deterministic().run(&cases, |masks| {
		check_graph(&masks).map_err(|e| TestCaseError::fail(e.to_string()))
	})?;
	Ok(())
}

#[gtest]
fn the_shared_leaf_keeps_each_binding_and_polarity_in_adjoint_order() -> Result<()> {
	let original = linked_pair()?;
	for skip in [true, false] {
		let checked = original.prune(&[(branch(&original)?, skip)], CompileLimits::default())?;
		let mut trace = Trace::default();
		direct::run(
			checked.runnable().or_fail()?,
			&mut trace,
			&inputs(2.0, Some(skip))?,
			InterpreterLimits::default(),
		)?;
		let mut expected = Vec::new();
		if skip {
			expected.push(Event::Reset(0));
		}
		// In reverse order, t - 1 is 1 on a with control b = 0.
		// Then t is 2 on b with control a = 1.
		for (target, qubit, positive, radians) in [(0, 1, false, 1.0), (1, 0, true, 0.5)] {
			let controls = vec![QuantumControl { qubit, positive }];
			expected.push(Event::Gate(
				GateKind::Rz,
				vec![radians],
				vec![target],
				controls.clone(),
				true,
			));
			expected.push(Event::Gate(
				GateKind::X,
				vec![],
				vec![target],
				controls,
				true,
			));
		}
		verify_eq!(trace.0, expected)?;
	}
	Ok(())
}

// Embed a scalar at index 1 and a matrix at index 7 in a caller with unused
// local definitions. Removing those definitions must not repack either bank.
fn captured_choice() -> Result<VerifiedRoutineProgram> {
	use crate::{
		Angle, MatrixPolicy, Numerical, NumericalOperator, QuantumPayload,
		classical::ScalarType,
		quantum::{Gate, QuantumRegionBuilder},
		ssa::{Captures, CoherentOperation, RoutineBody, Type},
	};
	use std::{collections::BTreeMap, f64::consts::FRAC_PI_4};
	let limits = CompileLimits::default();
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	builder.parameter("theta")?;
	builder.gate(Gate::S, &[builder.qubit(0)?], &[])?;
	let outside = Routine::<Unitary>::from_region(&builder.finish()?, limits)?;
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	let theta = Angle::parameter(builder.parameter("theta")?)?;
	builder.global_phase(theta, &[])?;
	let middle = Routine::<Unitary>::from_region(&builder.finish()?, limits)?;
	let policy = MatrixPolicy::default();
	let matrix = NumericalOperator::from_fn(2, policy, |i, j| {
		num_complex::Complex64::from(f64::from(i != j))
	})?;
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	builder.parameter("theta")?;
	builder.numerical(matrix.clone(), &[builder.qubit(0)?], &[])?;
	let one = Routine::<Numerical>::from_region(&builder.finish()?, 0.0, policy, limits)?;
	let zero = middle.conjugated_by(&outside, limits)?;
	let linked = import_pair(&zero.select(&one, limits)?)?;
	let mut table = linked.program().clone();
	for row in &mut table.routines {
		if let RoutineBody::Coherent(body) = &mut row.body {
			for item in &mut body.instructions {
				if let CoherentOperation::Matrix { capture, .. } = &mut item.operation {
					*capture = 7;
				}
			}
		}
	}
	// Use the capture in place of the caller's theta + 0.0.
	let sum = table
		.blocks
		.iter_mut()
		.filter(|block| block.region == table.entry)
		.flat_map(|block| &mut block.instructions)
		.find(|item| matches!(item.kind, InstructionKind::Binary { .. }))
		.or_fail()?;
	sum.kind = InstructionKind::Capture {
		index: 1,
		ty: Type::Scalar(ScalarType::Float(FloatWidth::F64)),
	};
	let captures = Captures {
		scalars: vec![
			ScalarValue::boolean(false),
			ScalarValue::floating(FloatWidth::F64, FRAC_PI_4)?,
		]
		.into(),
		exact: BTreeMap::from([(1, Angle::pi(1, 4)?)]).into(),
		quantum: BTreeMap::from([(
			7,
			QuantumPayload::Matrix {
				matrix,
				control_states: std::sync::Arc::from([]),
			},
		)])
		.into(),
	};
	Ok(table.verify_with_captures(captures, limits)?)
}

#[gtest]
fn both_select_arms_and_both_conjugation_children_keep_their_captures() -> Result<()> {
	let input = captured_choice()?;
	let checked = input.prune(&[(branch(&input)?, false)], CompileLimits::default())?;
	verify_eq!(
		checked.captures().exact.get(&1),
		input.captures().exact.get(&1)
	)?;
	let (index, matrix, _) = checked.reachable_matrices().next().or_fail()?;
	verify_eq!(index, 7)?;
	verify_eq!(
		matrix.storage(),
		input.reachable_matrices().next().or_fail()?.1.storage()
	)?;
	let mut trace = Trace::default();
	direct::run(
		checked.runnable().or_fail()?,
		&mut trace,
		&inputs(2.0, Some(false))?,
		InterpreterLimits::default(),
	)?;
	let selector = |positive| vec![QuantumControl { qubit: 1, positive }];
	verify_eq!(
		trace.0,
		vec![
			Event::Matrix(7, vec![0], selector(true), true),
			Event::Gate(GateKind::S, vec![], vec![0], vec![], false),
			Event::Gate(
				GateKind::GlobalPhase,
				vec![std::f64::consts::FRAC_PI_4],
				vec![],
				selector(false),
				true
			),
			Event::Gate(GateKind::S, vec![], vec![0], vec![], true),
		]
	)
}
