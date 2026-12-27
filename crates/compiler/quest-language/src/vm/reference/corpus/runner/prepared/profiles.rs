//! Compare shared profiles with actual backend requests.
use super::*;

#[gtest]
fn two_late_bound_lanes_follow_caller_order_across_repeated_adjoint_calls() -> Result<()> {
	let program = source(
		"gate pulse(theta) a { rx(theta) a; }
		qubit[2] c; qubit[2] q;
		pow(-2) @ negctrl @ pulse(0.75) c, q;",
	)?;
	let runnable = program.runnable().or_fail()?;
	let limits = InterpreterLimits::default();
	let inputs = RunInputs::default();
	let dispatch = prepare_dispatch(runnable, limits)?;
	let mut ids = Vec::new();
	for (id, gate) in dispatch.gates() {
		verify_true!(matches!(gate, PreparedGate::LateBound))?;
		ids.push(id);
	}
	verify_eq!(ids.len(), 2)?;
	verify_lt!(ids.first(), ids.last())?;
	ids.reverse();
	let mut plain = Trace::default();
	let mut replay = Trace::default();
	let output = direct::run(runnable, &mut plain, &inputs, limits)?;
	verify_eq!(
		direct::run_prepared(runnable, &dispatch, &mut replay, &inputs, limits)?,
		output
	)?;
	verify_eq!(replay.gates, plain.gates)?;
	verify_eq!(
		replay.prepared.iter().map(|p| p.0).collect::<Vec<_>>(),
		ids.repeat(2)
	)?;
	for (gate, (control, target)) in replay.gates.iter().zip([(1, 3), (0, 2), (1, 3), (0, 2)]) {
		verify_eq!(gate.targets, [target])?;
		verify_eq!(
			gate.controls,
			[QuantumControl {
				qubit: control,
				positive: false
			}]
		)?;
		verify_eq!(gate.parameters, [0.75f64.to_bits()])?;
		verify_true!(gate.inverse)?;
	}
	Ok(())
}

#[gtest]
fn a_procedure_binds_the_same_prepared_rotation_to_different_arguments() -> Result<()> {
	use crate::vm::RuntimeCause;
	let program = source(
		"def turn(qubit a, float theta) { pow(2) @ rz(theta) a; }
		qubit[2] q; turn(q[1], 0.25); turn(q[0], -0.5);",
	)?;
	let entry = program.runnable().or_fail()?;
	let defaults = InterpreterLimits::default();
	let bytes = prepare_dispatch(entry, defaults)?.retained_bytes();
	let exact = InterpreterLimits {
		storage_bytes: direct::runtime_storage(entry, defaults.call_frames)
			.or_fail()?
			.checked_add(bytes)
			.or_fail()?,
		..defaults
	};
	let dispatch = prepare_dispatch(entry, exact)?;
	let mut ids = dispatch.gates();
	let (id, binding) = ids.next().or_fail()?;
	verify_true!(matches!(binding, PreparedGate::LateBound))?;
	verify_true!(ids.next().is_none())?;
	let short = InterpreterLimits {
		storage_bytes: exact.storage_bytes.checked_sub(1).or_fail()?,
		..exact
	};
	verify_true!(matches!(
		prepare_dispatch(entry, short).err().or_fail()?.cause,
		RuntimeCause::StorageLimit
	))?;
	let inputs = RunInputs::default();
	let mut plain = Trace::default();
	let mut replay = Trace::default();
	let output = direct::run(entry, &mut plain, &inputs, exact)?;
	verify_eq!(
		direct::run_prepared(entry, &dispatch, &mut replay, &inputs, exact)?,
		output
	)?;
	verify_eq!(replay.gates, plain.gates)?;
	verify_eq!(
		replay.prepared.iter().map(|p| p.0).collect::<Vec<_>>(),
		[id; 4]
	)?;
	for (gate, (wire, angle)) in
		replay
			.gates
			.iter()
			.zip([(1, 0.25f64), (1, 0.25), (0, -0.5), (0, -0.5)])
	{
		verify_eq!(gate.targets, [wire])?;
		verify_eq!(gate.parameters, [angle.to_bits()])?;
	}
	for steps in 0..output.steps {
		let limits = InterpreterLimits { steps, ..exact };
		let mut plain = Trace::default();
		let mut replay = Trace::default();
		let expected = direct::run(entry, &mut plain, &inputs, limits)
			.err()
			.or_fail()?;
		let actual = direct::run_prepared(entry, &dispatch, &mut replay, &inputs, limits)
			.err()
			.or_fail()?;
		verify_true!(matches!(actual.cause, RuntimeCause::StepLimit))?;
		verify_eq!(actual.context, expected.context)?;
		verify_eq!(replay.gates, plain.gates)?;
		verify_true!(replay.gates.len().is_multiple_of(2))?;
	}
	Ok(())
}

#[gtest]
fn preparation_includes_the_unchosen_procedure_and_omits_an_unused_one() -> Result<()> {
	use crate::{classical::ScalarValue, vm::ClassicalValue};
	let program = source(
		"gate pair a { x a; z a; }
		def run(qubit a) { h a; pair a; reset a; }
		def unused(qubit a) { y a; }
		input bool flag; qubit q;
		if (flag) { run(q); } else { s q; }",
	)?;
	let runnable = program.runnable().or_fail()?;
	let limits = InterpreterLimits::default();
	let dispatch = prepare_dispatch(runnable, limits)?;
	verify_true!(dispatch.requires_reset())?;
	let gates = dispatch.gates().collect::<Vec<_>>();
	verify_eq!(gates.len(), 4)?;
	verify_true!(
		gates
			.windows(2)
			.all(|w| w.first().map(|g| g.0) < w.last().map(|g| g.0))
	)?;
	let mut inputs = RunInputs::default();
	inputs.insert("flag", ClassicalValue::Scalar(ScalarValue::boolean(false)))?;
	let mut replay = Trace::default();
	direct::run_prepared(runnable, &dispatch, &mut replay, &inputs, limits)?;
	verify_eq!(replay.gates.len(), 1)?;
	verify_eq!(replay.gates.first().or_fail()?.kind, GateKind::S)?;
	verify_eq!(
		replay.prepared.first().or_fail()?.0,
		gates.first().or_fail()?.0
	)
}

#[gtest]
fn zero_calls_and_empty_bodies_need_no_lanes_but_keep_their_checks() -> Result<()> {
	use crate::{
		classical::{ScalarValue, Width},
		vm::{ClassicalValue, RuntimeCause},
	};
	let checked = source(
		"gate flip a { x a; }
		gate empty a { pow(0) @ flip a; }
		input int i;
		qubit[2] q;
		empty q;
		pow(i) @ pow(0) @ ctrl @ flip q[i], q[0];",
	)?;
	let runnable = checked.runnable().or_fail()?;
	let limits = InterpreterLimits::default();
	let dispatch = prepare_dispatch(runnable, limits)?;
	verify_eq!(dispatch.gates().count(), 0)?;
	verify_eq!(dispatch.matrices().count(), 0)?;
	for i in [0, 1, 2] {
		let mut inputs = RunInputs::default();
		inputs.insert(
			"i",
			ClassicalValue::Scalar(ScalarValue::signed(Width::new(64)?, i)?),
		)?;
		let mut trace = Trace::default();
		let result = direct::run_prepared(runnable, &dispatch, &mut trace, &inputs, limits);
		match i {
			0 => verify_true!(matches!(result.err().or_fail()?.cause, RuntimeCause::Alias))?,
			1 => {
				result?;
			}
			_ => verify_true!(matches!(
				result.err().or_fail()?.cause,
				RuntimeCause::Value(crate::classical::ValueError::Index {
					index: 2,
					length: 2
				})
			))?,
		}
		verify_true!(trace.gates.is_empty())?;
	}
	Ok(())
}

#[gtest]
fn gate_ids_ignore_call_sites_but_distinguish_sign_order_and_lane_ordinal() -> Result<()> {
	use crate::{
		classical::{FloatWidth, ScalarValue, Width},
		vm::{ClassicalValue, RuntimeCause},
	};
	let checked = source(
		"gate turn(t) a { ry(t) a; }
		gate wrapper(t) a { turn(t) a; }
		input float theta; input int power;
		qubit[2] q; qubit left; qubit right;
		negctrl @ ctrl @ turn(0.5) left, right, q[1];
		negctrl @ ctrl @ inv @ turn(-0.25) right, left, q[0];
		ctrl @ negctrl @ turn(1.0) left, right, q[0];
		negctrl @ ctrl @ pow(power) @ wrapper(theta) left, right, q;",
	)?;
	let runnable = checked.runnable().or_fail()?;
	let defaults = InterpreterLimits::default();
	let publication = prepare_dispatch(runnable, defaults)?;
	let exact = InterpreterLimits {
		storage_bytes: direct::runtime_storage(runnable, defaults.call_frames)
			.or_fail()?
			.checked_add(publication.retained_bytes())
			.or_fail()?,
		..defaults
	};
	let dispatch = prepare_dispatch(runnable, exact)?;
	let short = InterpreterLimits {
		storage_bytes: exact.storage_bytes.checked_sub(1).or_fail()?,
		..exact
	};
	verify_true!(matches!(
		prepare_dispatch(runnable, short).err().or_fail()?.cause,
		RuntimeCause::StorageLimit
	))?;
	let ids = dispatch.gates().map(|(id, _)| id).collect::<Vec<_>>();
	verify_eq!(ids.len(), 3)?;
	verify_true!(ids.windows(2).all(|pair| pair.first() < pair.last()))?;
	verify_true!(publication.gates().all(|(id, _)| !ids.contains(&id)))?;
	let stale = checked.program().clone().verify(CompileLimits::default())?;
	for (power, theta) in [(1, -0.0), (0, 0.75), (-2, 0.25)] {
		let mut inputs = RunInputs::default();
		inputs.insert(
			"power",
			ClassicalValue::Scalar(ScalarValue::signed(Width::new(64)?, power)?),
		)?;
		inputs.insert(
			"theta",
			ClassicalValue::Scalar(ScalarValue::floating(FloatWidth::F64, theta)?),
		)?;
		let mut replay = Trace::default();
		let error = direct::run_prepared(
			stale.runnable().or_fail()?,
			&dispatch,
			&mut replay,
			&inputs,
			exact,
		)
		.err()
		.or_fail()?;
		verify_true!(matches!(
			error.cause,
			RuntimeCause::InvalidVerifiedProgram(_)
		))?;
		verify_true!(replay.gates.is_empty())?;
		let mut plain = Trace::default();
		let output = direct::run(runnable, &mut plain, &inputs, exact)?;
		verify_eq!(
			direct::run_prepared(runnable, &dispatch.clone(), &mut replay, &inputs, exact)?,
			output
		)?;
		verify_eq!(replay.gates, plain.gates)?;
		let seen = replay.prepared.iter().map(|p| p.0).collect::<Vec<_>>();
		let first = *seen.first().or_fail()?;
		let swapped = *seen.get(2).or_fail()?;
		verify_ne!(first, swapped)?;
		verify_true!(ids.contains(&first) && ids.contains(&swapped))?;
		let second = *ids
			.iter()
			.find(|&&id| id != first && id != swapped)
			.or_fail()?;
		let mut expected = vec![first, first, swapped];
		let lanes = if power < 0 {
			[second, first]
		} else {
			[first, second]
		};
		expected.extend(lanes.repeat(usize::try_from(power.unsigned_abs())?));
		verify_eq!(seen, expected)?;
		for (gate, (wire, angle, inverse, signs)) in replay.gates.iter().zip([
			(1, 0.5f64, false, [(2, false), (3, true)]),
			(0, -0.25, true, [(3, false), (2, true)]),
			(0, 1.0, false, [(2, true), (3, false)]),
		]) {
			verify_eq!(gate.targets, [wire])?;
			verify_eq!(gate.parameters, [angle.to_bits()])?;
			verify_eq!(gate.inverse, inverse)?;
			verify_eq!(
				gate.controls,
				signs.map(|(qubit, positive)| QuantumControl { qubit, positive })
			)?;
		}
		for gate in replay.gates.iter().skip(3) {
			verify_eq!(gate.parameters, [theta.to_bits()])?;
			verify_eq!(gate.inverse, power < 0)?;
		}
	}
	Ok(())
}

#[gtest]
fn generated_shared_graphs_bind_every_late_request_like_the_written_out_gates() -> Result<()> {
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
	// Build the graph and its independent expansion from the same choices.
	// Shrinking removes parents or changes a child into another earlier row.
	let cases = (
		prop::collection::vec((0usize..6, any::<bool>(), 0usize..=2), 1..=5),
		1usize..=4,
		prop_oneof![-3i32..0, 1..=3],
	);
	runner.run(&cases, |(parents, width, count)| {
		compare_graph(&parents, width, count).map_err(|e| TestCaseError::fail(e.to_string()))
	})?;
	Ok(())
}

fn compare_graph(parents: &[(usize, bool, usize)], width: usize, count: i32) -> Result<()> {
	use std::{
		collections::{BTreeMap, BTreeSet},
		fmt::Write as _,
	};
	let mut text = String::from("gate wave0(t) a { gphase(t); rx(t) a; }\n");
	// Each entry is the written-out sequence of leaf angles and directions
	// starting from a zero argument. All offsets are exact eighths.
	let mut leaves = vec![vec![(0i32, false)]];
	for (previous, &(other, inverse, repeat)) in parents.iter().enumerate() {
		let index = leaves.len();
		let earlier = other.checked_rem(index).or_fail()?;
		let modifier = if inverse { "inv @ " } else { "" };
		writeln!(
			text,
			"gate wave{index}(t) a {{ wave{previous}(t + 0.125) a; {modifier}pow({repeat}) @ wave{earlier}(t + 0.25) a; }}"
		)?;
		let mut expanded = leaves
			.get(previous)
			.or_fail()?
			.iter()
			.map(|&(n, d)| (n.saturating_add(1), d))
			.collect::<Vec<_>>();
		let mut right = leaves
			.get(earlier)
			.or_fail()?
			.iter()
			.map(|&(n, d)| (n.saturating_add(2), d ^ inverse))
			.collect::<Vec<_>>();
		if inverse {
			right.reverse();
		}
		expanded.extend(right.repeat(repeat));
		leaves.push(expanded);
	}
	writeln!(
		text,
		"qubit negative; qubit[{width}] q; negctrl @ pow({count}) @ wave{}(0.0) negative, q;",
		parents.len()
	)?;
	let checked = source(&text)?;
	let runnable = checked.runnable().or_fail()?;
	let limits = InterpreterLimits::default();
	let dispatch = prepare_dispatch(runnable, limits)?;
	let mut plain = Trace::default();
	let mut replay = Trace::default();
	let inputs = RunInputs::default();
	let output = direct::run(runnable, &mut plain, &inputs, limits)?;
	verify_eq!(
		direct::run_prepared(runnable, &dispatch, &mut replay, &inputs, limits)?,
		output
	)?;
	verify_eq!(replay.gates, plain.gates)?;
	let mut expected = Vec::new();
	for lane in 1..=width {
		for &(n, adjoint) in leaves.last().or_fail()? {
			let angle = f64::from(n) / 8.0;
			let mut pair = [(GateKind::GlobalPhase, vec![]), (GateKind::Rx, vec![lane])];
			if adjoint {
				pair.reverse();
			}
			for (kind, targets) in pair {
				let gate = Gate {
					kind,
					targets,
					parameters: vec![angle.to_bits()],
					controls: vec![QuantumControl {
						qubit: 0,
						positive: false,
					}],
					inverse: adjoint ^ (count < 0),
				};
				expected.push(((kind == GateKind::Rx, lane), gate));
			}
		}
	}
	if count < 0 {
		expected.reverse();
	}
	let wanted = std::iter::repeat_n(&expected, usize::try_from(count.unsigned_abs())?).flatten();
	let mut slots = BTreeMap::new();
	let mut actual = replay.gates.iter().zip(&replay.prepared);
	for (slot, gate) in wanted {
		let (request, &(id, _)) = actual.next().or_fail()?;
		verify_eq!(gate, request)?;
		verify_eq!(*slots.entry(*slot).or_insert(id), id)?;
	}
	verify_true!(actual.next().is_none())?;
	verify_eq!(replay.gates.len(), replay.prepared.len())?;
	let published = dispatch.gates().map(|(id, _)| id).collect::<Vec<_>>();
	verify_eq!(published.len(), width.saturating_mul(2))?;
	verify_eq!(slots.len(), published.len())?;
	verify_eq!(
		slots.into_values().collect::<BTreeSet<_>>().len(),
		published.len()
	)?;
	verify_eq!(
		published.iter().copied().collect::<BTreeSet<_>>(),
		replay.prepared.iter().map(|p| p.0).collect::<BTreeSet<_>>()
	)
}

#[gtest]
fn preparing_a_doubling_graph_keeps_one_leaf_for_billions_of_binding_paths() -> Result<()> {
	use std::fmt::Write as _;
	let mut text = String::from("gate turn0(t) a { rz(t) a; }\n");
	for parent in 1usize..=32 {
		let child = parent.checked_sub(1).or_fail()?;
		writeln!(
			text,
			"gate turn{parent}(t) a {{ turn{child}(t) a; turn{child}(t + 0.125) a; }}"
		)?;
	}
	text.push_str("qubit q; turn32(0.0) q;");
	let checked = source(&text)?;
	let runnable = checked.runnable().or_fail()?;
	let limits = InterpreterLimits {
		steps: 512,
		storage_bytes: 256 * 1024,
		..InterpreterLimits::default()
	};
	let mut result = None;
	let allocated =
		allocation_counter::measure(|| result = Some(prepare_dispatch(runnable, limits)));
	let dispatch = result.or_fail()??;
	verify_eq!(dispatch.gates().count(), 1)?;
	verify_le!(
		usize::try_from(allocated.bytes_total)?,
		limits.storage_bytes
	)?;
	// The caller must still check bindings in source order, under its own
	// step limit. Even the first successfully checked leaf cannot run yet.
	let mut trace = Trace::default();
	let error = direct::run_prepared(
		runnable,
		&dispatch,
		&mut trace,
		&RunInputs::default(),
		limits,
	)
	.err()
	.or_fail()?;
	verify_true!(matches!(error.cause, crate::vm::RuntimeCause::StepLimit))?;
	verify_true!(trace.gates.is_empty())
}
