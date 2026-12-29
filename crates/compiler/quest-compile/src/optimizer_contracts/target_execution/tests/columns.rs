use super::{AdmissionEvent, GateKind, Recorder, compile, dispatch, options};
use crate::{
	BoundGate, CostProfile, NativeWeights, Operation, OptimizationTarget, TargetOptions,
	TerminalOptions,
};
use googletest::prelude::*;
use num_complex::Complex64 as C;
use quest_language::{
	classical::ScalarValue,
	vm::{ClassicalValue, InterpreterLimits, QuantumBackend, RunInputs},
};
use std::{io, ops::ControlFlow::Continue};

fn observe(recorder: &mut Recorder, visit: super::super::replay::Visit<'_>) -> io::Result<()> {
	if visit.physical.id.operation != recorder.requests.len() % 4 {
		return Err(io::Error::other("out of order physical operation"));
	}
	recorder.requests.push((
		visit.physical.id,
		visit.physical.operation.clone(),
		visit.targets.to_vec(),
		visit
			.controls
			.iter()
			.map(|c| (c.qubit, c.positive))
			.collect(),
	));
	Ok(())
}

fn mix_options() -> Result<TargetOptions> {
	let weights = NativeWeights {
		dispatch: std::num::NonZeroU32::new(32).or_fail()?,
		..Default::default()
	};
	let options = TargetOptions::default_for(OptimizationTarget::once(
		options(3)?.target().deployment(),
		CostProfile::NativeV2(weights),
	)?)
	.with_terminal(TerminalOptions::new(64, 3, 2, 1 << 20, 1 << 20)?);
	Ok(options)
}

#[gtest]
fn all_columns_keep_phase_signs_and_actuals_across_changing_branches() -> Result<()> {
	use proptest::{
		collection::vec,
		test_runner::{Config, RngAlgorithm, TestCaseError, TestRng, TestRunner},
	};
	let source = compile(
		"def mix(qubit a,qubit b,qubit c) { gphase(0.375); negctrl @ cx c,a,b; negctrl @ cz c,a,b; negctrl @ x b,a; negctrl @ z b,a; x c; } input bool flip; qubit[3] q; if (flip) { mix(q[2],q[0],q[1]); } else { mix(q[0],q[1],q[2]); }",
	)?;
	let options = mix_options()?;
	let ledger = crate::BudgetLedger::new(options.limits());
	let target = source.publication(&super::path(&source))?.publish_target(
		&options,
		&dispatch(&source)?,
		&ledger,
	)?;
	verify_eq!(target.fused_window_count(), 1)?;
	let selected = target.structured().or_fail()?;
	let positions = selected.physical().map(|op| op.id).collect::<Vec<_>>();
	verify_eq!(positions.len(), 4)?;
	let run = |flips: Vec<bool>| -> Result<()> {
		for flip in flips {
			let mut input = RunInputs::default();
			input.insert("flip", ClassicalValue::Scalar(ScalarValue::boolean(flip)))?;
			let mut recorder = Recorder::default();
			selected.run(
				&mut recorder,
				&input,
				InterpreterLimits::default(),
				Some(observe),
			)?;
			verify_true!(recorder.events.is_empty())?;
			verify_eq!(
				recorder.requests.iter().map(|r| r.0).collect::<Vec<_>>(),
				positions
			)?;
			columns(&recorder.requests, if flip { [4, 1, 2] } else { [1, 2, 4] })?;
		}
		Ok(())
	};
	run(vec![true, false, true])?;
	let mut runner = TestRunner::new_with_rng(
		Config {
			cases: 24,
			failure_persistence: None,
			..Default::default()
		},
		TestRng::deterministic_rng(RngAlgorithm::ChaCha),
	);
	runner.run(&vec(proptest::bool::ANY, 1..10), |args| {
		run(args).map_err(|error| TestCaseError::fail(error.to_string()))
	})?;
	Ok(())
}

#[expect(
	clippy::arithmetic_side_effects,
	reason = "Three-bit indices and unit complex amplitudes"
)]
fn columns(requests: &[super::Request], [a, b, c]: [usize; 3]) -> Result<()> {
	for column in 0usize..8 {
		// Scalar reference in source order, signed permutation on the three actual wires.
		let mut expected = column;
		let mut phase = C::from_polar(1., 0.375);
		if expected & c == 0 && expected & a != 0 {
			expected ^= b;
			if expected & b != 0 {
				phase = -phase;
			}
		}
		if expected & b == 0 {
			expected ^= a;
			if expected & a != 0 {
				phase = -phase;
			}
		}
		expected ^= c;
		let mut row = column;
		let mut coefficient = C::new(1., 0.);
		for (_, operation, targets, controls) in requests {
			if controls
				.iter()
				.any(|(wire, positive)| (row & (1 << wire) != 0) != *positive)
			{
				continue;
			}
			match (operation, targets.as_slice()) {
				(Operation::GlobalPhase { radians, .. }, []) => {
					coefficient *= C::from_polar(1., *radians);
				}
				(
					Operation::Gate {
						gate: BoundGate::X, ..
					},
					[target],
				) => row ^= 1 << target,
				(Operation::Numerical { matrix, .. }, [target]) => {
					let input = (row >> target) & 1;
					verify_eq!(matrix.view()[(input, input)], C::default())?;
					coefficient *= matrix.view()[(input ^ 1, input)];
					row ^= 1 << target;
				}
				_ => return fail!("unexpected physical operation"),
			}
		}
		// Every diagonal entry of each selected product is exactly zero.
		// The remaining single coefficient includes the unaligned global phase.
		verify_eq!(row, expected)?;
		verify_le!((coefficient - phase).norm(), 4. * f64::EPSILON)?;
	}
	Ok(())
}

#[gtest]
fn closed_source_keeps_each_projected_column_and_rebinds_a_shared_window() -> Result<()> {
	let source = compile(
		"def mix(qubit a,qubit b,qubit c) { gphase(0.375); negctrl @ cx c,a,b; negctrl @ cz c,a,b; negctrl @ x b,a; negctrl @ z b,a; x c; } qubit[3] q; mix(q[2],q[0],q[1]); mix(q[0],q[1],q[2]);",
	)?;
	let original = dispatch(&source)?;
	let options = mix_options()?;
	let ledger = crate::BudgetLedger::new(options.limits());
	let target = source
		.publication(&super::path(&source))?
		.publish_target(&options, &original, &ledger)?;
	verify_eq!(target.fused_window_count(), 1)?;
	let selected = target.structured().or_fail()?;
	verify_eq!(selected.dispatch().gates().count(), 0)?;
	let positions = selected.physical().map(|op| op.id).collect::<Vec<_>>();
	verify_eq!(positions.len(), 4)?;
	let inputs = RunInputs::default();
	let limits = InterpreterLimits::default();
	let mut recorder = Recorder::default();
	let expected = original.run_admitted(
		&mut Recorder::default(),
		&original.admit_inputs::<io::Error>(&inputs)?,
		limits,
	)?;
	let total = selected.run(&mut recorder, &inputs, limits, Some(observe))?;
	verify_eq!(total, expected)?;
	verify_true!(recorder.events.is_empty())?;
	verify_eq!(
		recorder.requests.iter().map(|r| r.0).collect::<Vec<_>>(),
		positions.repeat(2)
	)?;
	let (first, second) = recorder.requests.split_at_checked(4).or_fail()?;
	columns(first, [4, 1, 2])?;
	columns(second, [1, 2, 4])?;
	let exact = InterpreterLimits {
		steps: total.steps,
		..limits
	};
	let mut profiles = 0usize;
	let mut phases = vec![];
	let mut frozen = selected.close(
		exact,
		usize::MAX,
		Recorder::MATRIX,
		Some(observe),
		|event| {
			match event {
				AdmissionEvent::Profile(_) => profiles = profiles.saturating_add(1),
				AdmissionEvent::Builtin { count: 1, request }
					if request.gate == GateKind::GlobalPhase =>
				{
					phases.extend(request.parameters.iter().map(|angle| angle.to_bits()));
				}
				_ => {}
			}
			Continue(())
		},
	)?;
	verify_eq!(profiles, 0)?;
	verify_eq!(phases, [0.375_f64.to_bits(); 2])?;
	verify_eq!(frozen.dispatch().output(), &expected)?;
	verify_eq!(frozen.dispatch().gates().count(), 0)?;
	verify_eq!(
		selected
			.closed_physical(&frozen)?
			.map(|op| op.id)
			.collect::<Vec<_>>(),
		positions
	)?;
	for _ in 0..2 {
		let mut backend = Recorder::default();
		selected.replay(&mut frozen, &mut backend)?;
		verify_true!(backend.events.is_empty())?;
		verify_eq!(
			backend.requests.iter().map(|r| r.0).collect::<Vec<_>>(),
			positions.repeat(2)
		)?;
		let (first, second) = backend.requests.split_at_checked(4).or_fail()?;
		columns(first, [4, 1, 2])?;
		columns(second, [1, 2, 4])?;
	}
	let short = InterpreterLimits {
		steps: total.steps.checked_sub(1).or_fail()?,
		..limits
	};
	let failure = selected
		.run(&mut Recorder::default(), &inputs, short, Some(observe))
		.err()
		.or_fail()?;
	verify_true!(matches!(
		failure.cause,
		quest_language::vm::RuntimeCause::StepLimit
	))?;
	let denied = selected
		.close(short, usize::MAX, Recorder::MATRIX, Some(observe), |_| {
			Continue(())
		})
		.err()
		.or_fail()?;
	verify_true!(matches!(
		denied.cause,
		quest_language::vm::RuntimeCause::StepLimit
	))?;
	verify_eq!(
		(
			denied.block,
			denied.instruction,
			denied.span,
			denied.context
		),
		(
			failure.block,
			failure.instruction,
			failure.span,
			failure.context
		)
	)
}
