use googletest::{Result, prelude::*};
#[allow(unused_imports)]
use quest_compile::prelude::*;
use quest_compile::{
	AffinePhaseOperation as A, Cnot, ParityOptions, RBig, fold_parity, fold_parity_candidate,
};

#[gtest]
fn complemented_rz_keeps_the_exact_scalar_phase() -> Result<()> {
	let one = RBig::from(1);
	let source = [
		A::X { target: 0 },
		A::Rz {
			target: 0,
			coefficient: one.clone(),
		},
		A::X { target: 0 },
		A::Rz {
			target: 0,
			coefficient: one,
		},
	];
	expect_true!(
		fold_parity(1, &source, ParityOptions::default())?
			.operations()
			.is_empty()
	);
	let source = [A::Rz {
		target: 0,
		coefficient: RBig::from(2),
	}; 1];
	let result = fold_parity(1, &source, ParityOptions::default())?;
	expect_eq!(result.operations(), &source);
	Ok(())
}

#[gtest]
fn repeated_parity_phase_and_affine_x_network_fold_exactly() -> Result<()> {
	let phase = A::Phase {
		target: 0,
		coefficient: RBig::from_parts_signed(1.into(), 4.into()),
	};
	let cx = A::Cnot(Cnot {
		control: 1,
		target: 0,
	});
	let source = [cx.clone(), phase.clone(), cx.clone(), cx.clone(), phase, cx];
	let result = fold_parity(2, &source, ParityOptions::default())?;
	expect_eq!(result.operations().len(), 3);
	expect_true!(
		fold_parity(
			2,
			&source,
			ParityOptions {
				max_coefficient_bits: 0,
				..ParityOptions::default()
			}
		)
		.is_err()
	);
	Ok(())
}

#[gtest]
fn shared_pivot_reuses_symmetric_difference_and_restores_the_wire() -> Result<()> {
	let cx10 = A::Cnot(Cnot {
		control: 1,
		target: 0,
	});
	let cx20 = A::Cnot(Cnot {
		control: 2,
		target: 0,
	});
	let phase = A::Phase {
		target: 0,
		coefficient: RBig::from_parts_signed(1.into(), 4.into()),
	};
	let source = [
		cx10.clone(),
		phase.clone(),
		cx10.clone(),
		cx10.clone(),
		cx20.clone(),
		phase,
		cx20,
		cx10,
	];
	let result = fold_parity(3, &source, ParityOptions::default())?;
	expect_eq!(result.operations().len(), 6);
	for basis in 0..8 {
		expect_eq!(
			evaluate(&source, basis),
			evaluate(result.operations(), basis)
		);
	}
	Ok(())
}

#[gtest]
fn parity_candidate_can_be_longer_while_the_existing_pass_retains_input() -> Result<()> {
	let phase = A::Phase {
		target: 0,
		coefficient: RBig::from_parts_signed(1.into(), 4.into()),
	};
	let source = [
		phase.clone(),
		A::Cnot(Cnot {
			control: 1,
			target: 0,
		}),
		phase,
	];
	let candidate = fold_parity_candidate(2, &source, ParityOptions::default(), 5)?;
	expect_eq!(candidate.operations().len(), 5);
	for basis in 0..4 {
		expect_eq!(
			evaluate(&source, basis),
			evaluate(candidate.operations(), basis)
		);
	}
	expect_true!(fold_parity_candidate(2, &source, ParityOptions::default(), 4).is_err());
	expect_eq!(
		fold_parity(2, &source, ParityOptions::default())?.operations(),
		&source
	);
	Ok(())
}

#[gtest]
fn program_candidate_expands_a_window_after_a_fence_with_fresh_ids() -> Result<()> {
	use quest_compile::{Gate, QuantumRegionBuilder};
	let mut builder = QuantumRegionBuilder::new(2, 0)?;
	let q = builder.qubit(0)?;
	let r = builder.qubit(1)?;
	builder.gate(Gate::H, &[q], &[])?;
	builder.gate(Gate::T, &[q], &[])?;
	builder.gate(
		Gate::X,
		&[q],
		&[quest_compile::Control::new(
			r,
			quest_compile::ControlState::One,
		)],
	)?;
	builder.gate(Gate::T, &[q], &[])?;
	let original = builder.finish()?;
	let (candidate, report) = original
		.clone()
		.parity_candidate(ParityOptions::default(), 6)?;
	expect_eq!(candidate.schedule().len(), 6);
	expect_eq!(
		report.claim().kind(),
		quest_compile::PassClaim::ExactAlgebra
	);
	expect_eq!(report.accepted_windows, 1);
	let ids = candidate
		.schedule()
		.iter()
		.copied()
		.collect::<std::collections::BTreeSet<_>>();
	expect_eq!(ids.len(), 6);
	candidate.bind(&[])?.plan()?;
	let (unchanged, _) = original.optimize_parity(ParityOptions::default())?;
	expect_eq!(unchanged.schedule().len(), 4);
	Ok(())
}

#[gtest]
fn program_candidate_can_start_after_an_earlier_affine_window() -> Result<()> {
	use quest_compile::{Gate, QuantumRegionBuilder};
	let mut builder = QuantumRegionBuilder::new(2, 0)?;
	let q = builder.qubit(0)?;
	let r = builder.qubit(1)?;
	builder.gate(Gate::T, &[q], &[])?;
	builder.gate(Gate::H, &[q], &[])?;
	builder.gate(Gate::T, &[q], &[])?;
	builder.gate(
		Gate::X,
		&[q],
		&[quest_compile::Control::new(
			r,
			quest_compile::ControlState::One,
		)],
	)?;
	builder.gate(Gate::T, &[q], &[])?;
	let original = builder.finish()?;
	let retained = original.schedule()[0..2].to_vec();
	let (candidate, report) = original.parity_candidate_from(2, ParityOptions::default(), 7)?;
	expect_eq!(report.accepted_windows, 1);
	expect_eq!(report.candidate_window, Some((2, 5)));
	expect_eq!(candidate.schedule().len(), 7);
	expect_eq!(&candidate.schedule()[0..2], retained.as_slice());
	candidate.bind(&[])?.plan()?;
	Ok(())
}

#[gtest]
fn bound_symbolic_parity_cancels_only_after_original_binding_and_claims_a_fresh_result()
-> Result<()> {
	use quest_compile::{Angle, Gate, QuantumRegionBuilder};
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	let p = builder.parameter("p")?;
	let q = builder.qubit(0)?;
	let angle = Angle::parameter(p)?;
	builder.gate(Gate::Phase(angle.clone()), &[q], &[])?;
	builder.gate(Gate::Phase(angle.negated()?), &[q], &[])?;
	let ideal = builder.finish()?;
	let bound = ideal.clone().bind(&[(p, 0.25)])?;
	let (candidate, report) =
		ideal.parity_bound_candidate_from(&bound, 0, ParityOptions::default(), 2)?;
	expect_eq!(report.accepted_windows, 1);
	expect_eq!(candidate.instructions().len(), 0);
	expect_eq!(
		report.claim().kind(),
		quest_compile::PassClaim::ExactReplayed
	);
	expect_eq!(
		report.claim().input(),
		quest_compile::OptimizerSnapshot::Bound(bound.snapshot_id())
	);
	expect_eq!(
		report.claim().output(),
		quest_compile::OptimizerSnapshot::Bound(candidate.snapshot_id())
	);
	expect_ne!(candidate.source_snapshot_id(), bound.source_snapshot_id());
	let (origin, values) = report.source_binding().or_fail()?;
	expect_eq!(origin, ideal.snapshot_id());
	expect_eq!(values.get(&p), Some(&0.25));
	candidate.plan()?;
	Ok(())
}

#[gtest]
fn bound_symbolic_parity_falls_back_on_new_overflow_and_rejects_foreign_bound_input() -> Result<()>
{
	use quest_compile::{Angle, Gate, QuantumRegionBuilder};
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	let p = builder.parameter("p")?;
	let q = builder.qubit(0)?;
	let angle = Angle::parameter(p)?;
	builder.gate(Gate::Phase(angle.clone()), &[q], &[])?;
	builder.gate(Gate::Phase(angle), &[q], &[])?;
	let ideal = builder.finish()?;
	let bound = ideal.clone().bind(&[(p, f64::MAX)])?;
	let (candidate, report) =
		ideal.parity_bound_candidate_from(&bound, 0, ParityOptions::default(), 2)?;
	expect_eq!(report.accepted_windows, 0);
	expect_eq!(candidate.snapshot_id(), bound.snapshot_id());
	let mut foreign_builder = QuantumRegionBuilder::new(1, 0)?;
	foreign_builder.gate(Gate::X, &[foreign_builder.qubit(0)?], &[])?;
	let foreign = foreign_builder.finish()?.bind(&[])?;
	expect_true!(
		ideal
			.parity_bound_candidate_from(&foreign, 0, ParityOptions::default(), 2)
			.is_err()
	);
	Ok(())
}

#[gtest]
fn bound_parity_keeps_rz_two_pi_scalar_and_signed_zero_source() -> Result<()> {
	use quest_compile::{Angle, Gate, Operation, QuantumRegionBuilder};
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	let q = builder.qubit(0)?;
	builder.gate(Gate::Rz(Angle::pi(2, 1)?), &[q], &[])?;
	let ideal = builder.finish()?;
	let bound = ideal.clone().bind(&[])?;
	let (candidate, report) =
		ideal.parity_bound_candidate_from(&bound, 0, ParityOptions::default(), 1)?;
	expect_eq!(report.accepted_windows, 1);
	let [phase] = candidate.instructions() else {
		return Err(std::io::Error::other("expected scalar phase").into());
	};
	expect_true!(
		matches!(phase.operation(), Operation::GlobalPhase { radians, controls }
        if radians.to_bits() == std::f64::consts::PI.to_bits() && controls.is_empty())
	);

	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	let p = builder.parameter("p")?;
	let q = builder.qubit(0)?;
	builder.gate(Gate::Phase(Angle::parameter(p)?), &[q], &[])?;
	let ideal = builder.finish()?;
	let bound = ideal.clone().bind(&[(p, -0.0)])?;
	let (candidate, report) =
		ideal.parity_bound_candidate_from(&bound, 0, ParityOptions::default(), 1)?;
	expect_eq!(report.accepted_windows, 0);
	expect_eq!(candidate.snapshot_id(), bound.snapshot_id());
	Ok(())
}

#[gtest]
fn bound_parity_precharges_original_binding_and_independent_affine_replay() -> Result<()> {
	use quest_compile::{Angle, Gate, LinearOptions, QuantumRegionBuilder};
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	let p = builder.parameter("p")?;
	let q = builder.qubit(0)?;
	let mixed = Angle::parameter(p)?.added(&Angle::affine(
		RBig::from_parts_signed(1.into(), 8.into()),
		RBig::from_parts_signed(1.into(), 4.into()),
	)?)?;
	builder.gate(Gate::Phase(mixed.clone()), &[q], &[])?;
	builder.gate(Gate::Phase(mixed.negated()?), &[q], &[])?;
	let ideal = builder.finish()?;
	let bound = ideal.clone().bind(&[(p, 0.5)])?;
	let options = ParityOptions {
		linear: LinearOptions {
			max_work: 3,
			..LinearOptions::default()
		},
		..ParityOptions::default()
	};
	expect_true!(
		ideal
			.parity_bound_candidate_from(&bound, 0, options, 2)
			.is_err()
	);
	let (candidate, report) =
		ideal.parity_bound_candidate_from(&bound, 0, ParityOptions::default(), 2)?;
	expect_eq!(report.accepted_windows, 1);
	expect_true!(candidate.instructions().is_empty());
	Ok(())
}

fn evaluate(operations: &[A], mut basis: u64) -> (u64, RBig) {
	let mut phase = RBig::from(0);
	for operation in operations {
		let addition = match operation {
			A::X { target } => {
				basis ^= 1u64 << target;
				continue;
			}
			A::Cnot(gate) => {
				if basis & (1u64 << gate.control) != 0 {
					basis ^= 1u64 << gate.target;
				}
				continue;
			}
			A::Phase {
				target,
				coefficient,
			} => {
				if basis & (1u64 << target) != 0 {
					coefficient.clone()
				} else {
					RBig::from(0)
				}
			}
			A::Rz {
				target,
				coefficient,
			} => {
				let sign = if basis & (1u64 << target) != 0 { 1 } else { -1 };
				std::ops::Mul::mul(coefficient, RBig::from_parts_signed(sign.into(), 2.into()))
			}
			A::GlobalPhase { coefficient } => coefficient.clone(),
		};
		phase = std::ops::Add::add(phase, addition);
	}
	let period = std::ops::Mul::mul(phase.denominator(), dashu_int::IBig::from(2));
	let remainder = std::ops::Rem::rem(phase.numerator(), &period);
	let numerator = std::ops::Rem::rem(std::ops::Add::add(remainder, &period), period);
	(
		basis,
		RBig::from_parts(numerator, phase.denominator().clone()),
	)
}
const fn random(state: &mut u64) -> u64 {
	*state ^= *state << 13;
	*state ^= *state >> 7;
	*state ^= *state << 17;
	*state
}
#[gtest]
fn seeded_affine_phase_windows_preserve_every_basis_column_and_scalar_phase() -> Result<()> {
	let mut state = 0xcafe_5eedu64;
	let mut accepted = false;
	for width in 1..=4 {
		for _ in 0..40 {
			let mut source = vec![];
			for _ in 0..80 {
				let target = usize::try_from(
					random(&mut state)
						.checked_rem(u64::try_from(width)?)
						.ok_or_else(|| std::io::Error::other("fixture width"))?,
				)?;
				let coefficient = RBig::from_parts_signed(
					i64::try_from(random(&mut state) % 17)?
						.checked_sub(8)
						.ok_or_else(|| std::io::Error::other("fixture numerator"))?
						.into(),
					4.into(),
				);
				source.push(match random(&mut state) % 5 {
					0 => A::X { target },
					1 if width > 1 => {
						let control = target
							.checked_add(1)
							.and_then(|value| value.checked_rem(width))
							.ok_or_else(|| std::io::Error::other("fixture target"))?;
						A::Cnot(Cnot { control, target })
					}
					2 => A::Rz {
						target,
						coefficient,
					},
					3 => A::GlobalPhase { coefficient },
					_ => A::Phase {
						target,
						coefficient,
					},
				});
			}
			let result = fold_parity(width, &source, ParityOptions::default())?;
			accepted |= result.operations().len() < source.len();
			for basis in 0..(1u64 << width) {
				expect_eq!(
					evaluate(&source, basis),
					evaluate(result.operations(), basis)
				);
			}
		}
	}
	expect_true!(accepted);
	Ok(())
}

#[gtest]
fn program_folding_retains_rz_scalar_phase_and_stops_at_effects_and_opaque_angles() -> Result<()> {
	use quest_compile::{Angle, Gate, Operation, QuantumRegionBuilder};
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	let q = builder.qubit(0)?;
	for _ in 0..2 {
		builder.gate(Gate::Rz(Angle::pi(1, 1)?), &[q], &[])?;
	}
	let (optimized, report) = builder
		.finish()?
		.optimize_parity(ParityOptions::default())?;
	expect_eq!(report.accepted_windows, 1);
	let bound = optimized.bind(&[])?;
	let [instruction] = bound.instructions() else {
		return Err(std::io::Error::other("expected retained scalar phase").into());
	};
	expect_true!(
		matches!(instruction.operation(), Operation::GlobalPhase { radians, controls } if radians.to_bits() == std::f64::consts::PI.to_bits() && controls.is_empty())
	);
	let mut builder = QuantumRegionBuilder::new(1, 1)?;
	let q = builder.qubit(0)?;
	let b = builder.bit(0)?;
	builder.gate(Gate::Rz(Angle::pi(1, 1)?), &[q], &[])?;
	builder.measure(q, b)?;
	builder.gate(Gate::Rz(Angle::pi(1, 1)?), &[q], &[])?;
	builder.reset(q)?;
	builder.gate(Gate::Phase(Angle::radians(0.3)?), &[q], &[])?;
	builder.gate(Gate::Phase(Angle::radians(-0.3)?), &[q], &[])?;
	let (unchanged, report) = builder
		.finish()?
		.optimize_parity(ParityOptions::default())?;
	expect_eq!(unchanged.schedule().len(), 6);
	expect_eq!(report.accepted_windows, 0);
	Ok(())
}

#[gtest]
fn negative_controls_and_explicit_edges_guard_parity_replacements() -> Result<()> {
	use quest_compile::{Control, ControlState, Gate, QuantumRegionBuilder};
	let mut builder = QuantumRegionBuilder::new(2, 0)?;
	let target = builder.qubit(0)?;
	let controls = [Control::new(builder.qubit(1)?, ControlState::Zero)];
	for _ in 0..2 {
		builder.gate(Gate::X, &[target], &controls)?;
	}
	let (unchanged, report) = builder
		.finish()?
		.optimize_parity(ParityOptions::default())?;
	expect_eq!(unchanged.schedule().len(), 2);
	expect_eq!(report.considered_windows, 0);
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	let target = builder.qubit(0)?;
	let first = builder.gate(Gate::T, &[target], &[])?;
	let second = builder.gate(Gate::Tdg, &[target], &[])?;
	builder.depend(first, second)?;
	let (unchanged, report) = builder
		.finish()?
		.optimize_parity(ParityOptions::default())?;
	expect_eq!(unchanged.schedule().len(), 2);
	expect_eq!(report.considered_windows, 0);
	let mut oversized = dashu_int::UBig::ZERO;
	oversized.set_bit(4097);
	expect_true!(
		fold_parity(
			1,
			&[A::GlobalPhase {
				coefficient: RBig::from(oversized)
			}],
			ParityOptions::default()
		)
		.is_err()
	);
	Ok(())
}

#[gtest]
fn canonical_first_window_candidate_preserves_two_pi_scalar_and_output_limit() -> Result<()> {
	use quest_compile::{Angle, Gate, Operation, QuantumRegionBuilder};
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	builder.gate(Gate::Rz(Angle::pi(2, 1)?), &[builder.qubit(0)?], &[])?;
	let source = builder.finish()?;
	expect_true!(
		source
			.clone()
			.parity_candidate(ParityOptions::default(), 0)
			.is_err()
	);
	let (candidate, report) = source.parity_candidate(ParityOptions::default(), 1)?;
	expect_eq!(report.accepted_windows, 1);
	let bound = candidate.bind(&[])?;
	let [instruction] = bound.instructions() else {
		return fail!("expected exact scalar phase");
	};
	expect_true!(
		matches!(instruction.operation(), Operation::GlobalPhase { radians, controls }
        if radians.to_bits() == std::f64::consts::PI.to_bits() && controls.is_empty())
	);
	Ok(())
}

#[gtest]
fn bound_parity_rejects_an_altered_fence_or_dependency_outside_the_window() -> Result<()> {
	use quest_compile::{Gate, QuantumRegionBuilder};
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	let q = builder.qubit(0)?;
	builder.gate(Gate::H, &[q], &[])?;
	builder.gate(Gate::X, &[q], &[])?;
	builder.gate(Gate::X, &[q], &[])?;
	let ideal = builder.finish()?;
	// Build a distinct bound region with a Z gate where the ideal source has H.
	let mut other = QuantumRegionBuilder::new(1, 0)?;
	let oq = other.qubit(0)?;
	let oa = other.gate(Gate::Z, &[oq], &[])?;
	other.gate(Gate::X, &[oq], &[])?;
	let oc = other.gate(Gate::X, &[oq], &[])?;
	let changed_gate = other.finish()?.bind(&[])?;
	expect_true!(matches!(
		ideal.parity_bound_candidate_from(&changed_gate, 0, ParityOptions::default(), 3),
		Err(quest_compile::Error::InvalidId)
	));
	// Build a distinct bound region with an extra explicit edge.
	let mut other_edge = QuantumRegionBuilder::new(1, 0)?;
	let eq = other_edge.qubit(0)?;
	let ea = other_edge.gate(Gate::H, &[eq], &[])?;
	other_edge.gate(Gate::X, &[eq], &[])?;
	let ec = other_edge.gate(Gate::X, &[eq], &[])?;
	other_edge.depend(ea, ec)?;
	let changed_edge = other_edge.finish()?.bind(&[])?;
	let _ = (oa, oc);
	expect_true!(matches!(
		ideal.parity_bound_candidate_from(&changed_edge, 0, ParityOptions::default(), 3),
		Err(quest_compile::Error::InvalidId)
	));
	Ok(())
}

#[gtest]
fn rejected_bound_parity_probe_charges_reconstruction_outside_the_linear_window() -> Result<()> {
	use quest_compile::{
		BoundParityPass, BudgetLedger, Error, Gate, OptimizationLimits, PortablePass,
		QuantumRegionBuilder,
	};
	let mut builder = QuantumRegionBuilder::new(1, 1)?;
	let q = builder.qubit(0)?;
	builder.gate(Gate::H, &[q], &[])?;
	builder.gate_if(builder.bit(0)?, true, Gate::X, &[q], &[])?;
	let bound = builder.finish()?.bind(&[])?;
	let mut pass = BoundParityPass::default();
	pass.0.linear.max_work = 1;
	pass.0.linear.max_bytes = 1;
	let limits = OptimizationLimits::default();
	let ledger = BudgetLedger::new(limits);
	let unchanged = pass.run(bound.clone(), &ledger)?;
	expect_eq!(unchanged.value().snapshot_id(), bound.snapshot_id());
	drop(unchanged);
	let used = ledger.usage();
	expect_gt!(used.peak_bytes, u64::try_from(bound.retained_bytes()?)?);
	expect_gt!(used.work, 1);
	expect_eq!(used.retained_bytes, 0);

	let tiny = BudgetLedger::new(OptimizationLimits::new(limits.max_work(), 1)?);
	expect_true!(matches!(
		pass.run(bound.clone(), &tiny),
		Err(Error::StorageLimit)
	));
	let tiny = BudgetLedger::new(OptimizationLimits::new(1, limits.max_bytes())?);
	expect_true!(matches!(
		pass.run(bound.clone(), &tiny),
		Err(Error::WorkLimit)
	));
	let exact = BudgetLedger::new(OptimizationLimits::new(used.work, used.peak_bytes)?);
	drop(pass.run(bound.clone(), &exact)?);
	expect_eq!(exact.usage(), used);
	for (work, bytes) in [
		(used.work.saturating_sub(1), used.peak_bytes),
		(used.work, used.peak_bytes.saturating_sub(1)),
	] {
		let short = BudgetLedger::new(OptimizationLimits::new(work, bytes)?);
		expect_true!(pass.run(bound.clone(), &short).is_err());
		expect_eq!(short.usage().retained_bytes, 0);
	}
	Ok(())
}

#[gtest]
fn bound_parity_pass_replays_a_reconstructed_input_before_publishing() -> Result<()> {
	use quest_compile::{
		BoundParityPass, BudgetLedger, Gate, OptimizationLimits, PortablePass, QuantumRegionBuilder,
	};
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	let p = builder.parameter("unused")?;
	for _ in 0..2 {
		builder.gate(Gate::X, &[builder.qubit(0)?], &[])?;
	}
	let ideal = builder.finish()?;
	let origin = ideal.snapshot_id();
	let bound = ideal.bind(&[(p, 0.75)])?;
	let ledger = BudgetLedger::new(OptimizationLimits::default());
	let pass = BoundParityPass::default();
	// Use the same cloned capacities for every measurement and replay.
	let run = |ledger: &BudgetLedger| pass.run(bound.clone(), ledger);
	let output = run(&ledger)?;
	verify_true!(output.value().instructions().is_empty())?;
	expect_ne!(output.value().source_snapshot_id(), origin);
	let (id, values) = output.report().source_binding().or_fail()?;
	expect_eq!(id, origin);
	expect_eq!(values.get(&p), Some(&0.75));
	expect_gt!(ledger.usage().retained_bytes, 0);
	drop(output);
	let used = ledger.usage();
	expect_eq!(used.retained_bytes, 0);
	for work in [used.work, u64::try_from(pass.0.linear.max_work)?] {
		let exact = BudgetLedger::new(OptimizationLimits::new(work, used.peak_bytes)?);
		let replay = run(&exact)?;
		expect_true!(replay.value().instructions().is_empty());
		let (source, binding) = replay.report().source_binding().or_fail()?;
		expect_eq!(source, origin);
		expect_eq!(binding.get(&p), Some(&0.75));
		drop(replay);
		expect_eq!(exact.usage(), used);
	}
	let short = BudgetLedger::new(OptimizationLimits::new(
		used.work.saturating_sub(1),
		used.peak_bytes,
	)?);
	let error = run(&short).err().or_fail()?;
	expect_true!(
		matches!(error, quest_compile::Error::WorkLimit),
		"{used:?} {error:?}"
	);
	expect_eq!(short.usage().retained_bytes, 0);
	let short = BudgetLedger::new(OptimizationLimits::new(
		used.work,
		used.peak_bytes.saturating_sub(1),
	)?);
	let error = run(&short).err().or_fail()?;
	expect_true!(
		matches!(error, quest_compile::Error::StorageLimit),
		"{used:?} {error:?}"
	);
	expect_eq!(short.usage().retained_bytes, 0);
	Ok(())
}
