//! Live resources retain their original publication coordinates.
use super::*;

#[gtest]
fn closed_resources_follow_positive_visits_and_keep_publication_ids() -> Result<()> {
	use crate::vm::direct::prepared::{GateBinding, ProfileOperation};
	use std::collections::BTreeSet;
	let program = source(
		"gate quiet a { z a; }
		gate tiny a { h a; }
		gate pair a { tiny a; s a; }
		def pulse(qubit a, int n) { pow(n) @ pair a; pow(n) @ x a; }
		qubit[2] q; int zero=0;
		pow(zero) @ quiet q;
		pow(zero) @ tiny q;
		y q[0]; pulse(q[0],0); pulse(q[1],2); pulse(q[0],0);",
	)?;
	let limits = InterpreterLimits::default();
	let dispatch = prepare_dispatch(program.runnable().or_fail()?, limits)?;
	let mut shapes = vec![];
	let mut closed = dispatch.close(limits, usize::MAX, Trace::MATRIX, |op| {
		if let ProfileOperation::Gate(gate, signs) = op {
			shapes.push((gate, signs.values().collect::<Vec<_>>()));
		}
	})?;
	verify_eq!(closed.prepared_routine_profiles(), 2)?;
	verify_eq!(closed.fixed_gates().count(), 1)?;
	verify_eq!(closed.matrices().len(), 0)?;
	verify_eq!(shapes.len(), 4)?;
	for gate in [GateKind::Y, GateKind::X, GateKind::H, GateKind::S] {
		verify_true!(shapes.contains(&(gate, vec![])))?;
	}
	let mut trace = Trace::default();
	closed.replay(&mut trace)?;
	let expected = [
		GateKind::Y,
		GateKind::H,
		GateKind::S,
		GateKind::H,
		GateKind::S,
		GateKind::X,
		GateKind::X,
	];
	verify_eq!(
		trace.gates.iter().map(|g| g.kind).collect::<Vec<_>>(),
		expected
	)?;
	let actual = trace
		.prepared
		.iter()
		.map(|&(id, _)| id)
		.collect::<BTreeSet<_>>();
	verify_eq!(actual.len(), 4)?;
	verify_eq!(
		closed.gates().map(|(id, _)| id).collect::<BTreeSet<_>>(),
		actual
	)?;
	let used = actual
		.iter()
		.filter_map(|&id| match dispatch.binding(id)? {
			GateBinding::Constant(index) => Some(index),
			_ => None,
		})
		.collect::<BTreeSet<_>>();
	verify_eq!(used.len(), 2)?;
	verify_eq!(
		closed
			.constant_actions()
			.map(|(i, _)| i)
			.collect::<BTreeSet<_>>(),
		used
	)?;
	verify_gt!(dispatch.constant_actions().len(), used.len())?;
	let peak = closed.peak_bytes();
	verify_ge!(peak, closed.retained_bytes())?;
	verify_true!(
		dispatch
			.close(
				limits,
				peak.checked_sub(1).or_fail()?,
				Trace::MATRIX,
				|_| {}
			)
			.is_err()
	)?;
	verify_eq!(
		dispatch
			.close(limits, peak, Trace::MATRIX, |_| {})?
			.output(),
		closed.output()
	)
}

#[gtest]
fn closed_projection_preserves_steps_and_requires_the_exact_publication() -> Result<()> {
	use direct::prepared::{AdmissionEvent, ProfileOperation};
	use std::ops::ControlFlow::Continue;
	let text = "qubit q; x q; z q; h q;";
	let checked = source(text)?;
	let run = checked.runnable().or_fail()?;
	let limits = InterpreterLimits::default();
	let table = checked.program();
	let block = table.blocks.first().or_fail()?;
	let positions = block
		.instructions
		.iter()
		.enumerate()
		.filter_map(|(i, item)| {
			matches!(item.kind, crate::ssa::InstructionKind::Gate { .. }).then_some(i)
		})
		.collect::<Vec<_>>();
	let [x, z, h] = positions.as_slice() else {
		return fail!("expected three gates");
	};
	// Changing the original policy must not alter an existing publication.
	let changed = std::cell::Cell::new(false);
	let keep = |id, index| id != block.id || changed.get() || index == *h;
	let selected = direct::prepared::prepare_projected(run, limits, &keep)?;
	let other = direct::prepared::prepare_projected(run, limits, &keep)?;
	changed.set(true);
	let replaced = direct::prepared::prepare_projected(run, limits, &keep)?;
	verify_true!(
		selected
			.close(limits, usize::MAX, Trace::MATRIX, |_| {})
			.is_err()
	)?;
	let mut observed = false;
	verify_true!(
		selected
			.close_observed(limits, usize::MAX, Trace::MATRIX, |_| {
				observed = true;
				std::ops::ControlFlow::Continue(())
			})
			.is_err()
	)?;
	verify_false!(observed)?;
	// The same instructions in a freshly verified snapshot cannot
	// authorize observation or replay through this projection.
	let foreign = source(text)?;
	let mismatch = selected
		.close_projected(
			foreign.runnable().or_fail()?,
			limits,
			usize::MAX,
			Trace::MATRIX,
			|_| {
				observed = true;
				Continue(())
			},
		)
		.err()
		.or_fail()?;
	verify_true!(matches!(
		mismatch.cause,
		crate::vm::RuntimeCause::InvalidVerifiedProgram(_)
	))?;
	verify_false!(observed)?;
	let mut bindings = vec![];
	let mut profiles = vec![];
	let mut plan = selected.close_projected(run, limits, usize::MAX, Trace::MATRIX, |event| {
		match event {
			AdmissionEvent::Builtin { count: 1, request } => bindings.push(request.gate),
			AdmissionEvent::Profile(ProfileOperation::Gate(gate, _)) => profiles.push(gate),
			_ => {}
		}
		Continue(())
	})?;
	verify_eq!(bindings, [GateKind::X, GateKind::Z, GateKind::H])?;
	verify_eq!(profiles, [GateKind::H])?;
	verify_true!(plan.active(block.id, *x) && plan.active(block.id, *z))?;
	verify_eq!(plan.fixed_gates().count(), 1)?;
	let mut trace = Trace::default();
	verify_true!(plan.replay(&mut trace).is_err())?;
	for wrong in [&other, &replaced, &other] {
		verify_true!(
			plan.replay_projected(wrong, &mut trace, |_, _, _, _| Ok(()))
				.is_err()
		)?;
	}
	verify_true!(
		direct::run_prepared(run, &selected, &mut trace, &RunInputs::default(), limits).is_err()
	)?;
	verify_true!(trace.gates.is_empty())?;
	let plain = direct::prepared::prepare_dispatch(run, limits)?;
	verify_true!(
		plain
			.close_projected(run, limits, usize::MAX, Trace::MATRIX, |_| Continue(()))
			.is_err()
	)?;
	verify_true!(
		plan.replay_projected(&plain, &mut trace, |_, _, _, _| Ok(()))
			.is_err()
	)?;
	verify_true!(trace.gates.is_empty())?;
	let mut visits = vec![];
	plan.replay_projected(&selected, &mut trace, |_, id, index, request| {
		visits.push((id, index, request.gate));
		Ok(())
	})?;
	verify_eq!(
		visits,
		[(block.id, *x, GateKind::X), (block.id, *z, GateKind::Z)]
	)?;
	verify_eq!(trace.gates.len(), 1)?;
	verify_eq!(trace.gates.first().or_fail()?.kind, GateKind::H)?;
	verify_eq!(
		plan.output(),
		&direct::run(run, &mut Trace::default(), &RunInputs::default(), limits)?
	)
}

fn signed_visits(counts: [i32; 3], fraction: i16) -> Result<()> {
	use direct::prepared::AdmissionEvent;
	let theta = f64::from(fraction) / 8.;
	let [a, b, c] = counts;
	let program = source(&format!(
		"gate pulse(t) a {{ rz(t) a; }}
		def step(qubit[2] q, int n, float[64] t) {{ pow(n) @ pulse(t) q; }}
		qubit[2] q; step(q,{a},{theta:?}); step(q,{b},0.125); step(q,{c},-0.25);"
	))?;
	let limits = InterpreterLimits::default();
	let dispatch = prepare_dispatch(program.runnable().or_fail()?, limits)?;
	let mut visits = vec![];
	let mut angles = vec![];
	let mut closed = dispatch.close_observed(limits, usize::MAX, Trace::MATRIX, |event| {
		match event {
			AdmissionEvent::Call { count, adjoint, .. } => visits.push((count, adjoint)),
			AdmissionEvent::GateAngle(angle) => angles.push(angle.to_bits()),
			_ => {}
		}
		std::ops::ControlFlow::Continue(())
	})?;
	verify_eq!(
		angles,
		[theta, theta, 0.125, 0.125, -0.25, -0.25].map(f64::to_bits)
	)?;
	verify_eq!(visits.len(), counts.len())?;
	for (visit, n) in visits.into_iter().zip(counts) {
		verify_eq!(visit, (usize::try_from(n.unsigned_abs())?, n < 0))?;
	}
	let ids = closed.gates().map(|(id, _)| id).collect::<Vec<_>>();
	verify_eq!(ids.len(), if counts == [0; 3] { 0 } else { 2 })?;
	let mut expected = vec![];
	for (n, t) in counts.into_iter().zip([theta, 0.125, -0.25]) {
		for _ in 0..n.unsigned_abs() {
			for lane in if n < 0 { [1, 0] } else { [0, 1] } {
				expected.push((*ids.get(lane).or_fail()?, lane, n < 0, t.to_bits()));
			}
		}
	}
	let mut actual = Trace::default();
	closed.replay(&mut actual)?;
	verify_eq!(actual.prepared.len(), expected.len())?;
	verify_eq!(actual.gates.len(), expected.len())?;
	for (((id, _), gate), (lane, target, inverse, bits)) in
		actual.prepared.iter().zip(&actual.gates).zip(expected)
	{
		verify_eq!(*id, lane)?;
		verify_eq!(gate.targets, [target])?;
		verify_eq!(gate.kind, GateKind::Rz)?;
		verify_eq!(gate.inverse, inverse)?;
		verify_eq!(gate.parameters, [bits])?;
	}
	Ok(())
}

#[gtest]
fn closed_signed_visits_reuse_two_lanes_and_rebind_every_angle() -> Result<()> {
	use proptest::{
		prelude::*,
		test_runner::{Config, RngAlgorithm, TestRng, TestRunner},
	};
	signed_visits([0; 3], 0)?;
	signed_visits([0, -2, 0], 1)?;
	let mut runner = TestRunner::new_with_rng(
		Config {
			failure_persistence: None,
			cases: 32,
			..Default::default()
		},
		TestRng::deterministic_rng(RngAlgorithm::ChaCha),
	);
	runner.run(
		&(proptest::array::uniform3(-3i32..=3), -24i16..=24),
		|(counts, n)| signed_visits(counts, n).map_err(|e| TestCaseError::fail(e.to_string())),
	)?;
	Ok(())
}

mod bindings;
mod repeat;
