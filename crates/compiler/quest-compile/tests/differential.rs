use googletest::{Result, prelude::*};
use num_complex::Complex64 as C;
use proptest::{
	prelude::*,
	test_runner::{Config, RngAlgorithm, TestRng, TestRunner},
};
use quest_compile::*;

#[path = "differential/products.rs"]
mod products;
#[path = "differential/reference.rs"]
mod reference;
use reference::{scalar_run, worst_column, worst_column_instructions};

fn runner() -> TestRunner {
	TestRunner::new_with_rng(
		Config {
			cases: 96,
			failure_persistence: None,
			..Config::default()
		},
		TestRng::deterministic_rng(RngAlgorithm::ChaCha),
	)
}

#[gtest]
fn randomized_exact_pass_and_fusion_preserve_all_complex_columns() {
	let mut runner = runner();
	let control = prop_oneof![
		2 => Just(None),
		1 => Just(Some(ControlState::Zero)),
		1 => Just(Some(ControlState::One)),
	];
	let gate = (
		0u8..10,
		-8i16..9,
		0usize..3,
		proptest::array::uniform2(control),
	);
	let cases = (proptest::collection::vec(gate, 0..40), 1usize..=3);
	let result = runner.run(&cases, |(gates, max_qubits)| {
		let mut builder = QuantumRegionBuilder::new(3, 0)?;
		for (kind, n, target, states) in gates {
			let gate = match kind {
				0 => Gate::X,
				1 => Gate::Y,
				2 => Gate::Z,
				3 => Gate::H,
				4 => Gate::S,
				5 => Gate::Sdg,
				6 => Gate::Rx(Angle::pi(n.into(), 4)?),
				7 => Gate::Rz(Angle::pi(n.into(), 4)?),
				8 => Gate::Ry(Angle::pi(n.into(), 4)?),
				_ => Gate::Phase(Angle::pi(n.into(), 4)?),
			};
			let controls = (0..3)
				.filter(|&wire| wire != target)
				.zip(states)
				.filter_map(|(wire, state)| state.map(|state| (wire, state)))
				.map(|(wire, state)| Ok(Control::new(builder.qubit(wire)?, state)))
				.collect::<quest_compile::Result<Vec<_>>>()?;
			builder.gate(gate, &[builder.qubit(target)?], &controls)?;
		}
		// Leave a guaranteed one-wire pair after a fence, even when
		// the generated prefix disappears during exact cleanup.
		builder.barrier(&[])?;
		for gate in [Gate::H, Gate::X] {
			builder.gate(gate, &[builder.qubit(0)?], &[])?;
		}
		let program = builder.finish()?;
		let original = program.clone().bind(&[])?.plan()?;
		let (exact, _) = program.optimize_exact()?;
		let bound = exact.bind(&[])?;
		let (fused, report) = bound.clone().fuse(FusionOptions {
			max_qubits,
			..FusionOptions::default()
		})?;
		prop_assert!(!report.rewrites.is_empty());
		prop_assert!(fused.instructions().len() < bound.instructions().len());
		for instruction in fused.instructions() {
			if let op @ Operation::Numerical { .. } = instruction.operation() {
				prop_assert!(op.qubits().count() <= max_qubits);
			}
		}
		for plan in [original, bound.plan()?] {
			let (error, column) = worst_column_instructions(
				plan.num_qubits(),
				plan.instructions(),
				fused.instructions(),
			)?;
			prop_assert!(error < 2e-12, "error {error} in column {column}");
		}
		Ok(())
	});
	expect_true!(result.is_ok(), "{result:?}");
}

#[gtest]
#[expect(
	clippy::arithmetic_side_effects,
	reason = "Independent floating point fixtures and bounded test indices cannot overflow integers"
)]
fn controlling_a_global_phase_changes_only_the_active_branch() -> Result<()> {
	let mut builder = QuantumRegionBuilder::new(2, 0)?;
	let control = builder.qubit(1)?;
	builder.global_phase(Angle::pi(1, 2)?, &[])?;
	let plan = builder
		.finish()?
		.into_unitary()?
		.controlled(&[Control::new(control, ControlState::One)])?
		.into_program()
		.bind(&[])?
		.plan()?;
	let state = vec![C::new(1.0, 0.0); 4];
	let result = scalar_run(&plan, state)?;
	expect_eq!(result[0], C::new(1.0, 0.0));
	expect_eq!(result[1], C::new(1.0, 0.0));
	expect_lt!((result[2] - C::new(0.0, 1.0)).norm(), 1e-15);
	expect_lt!((result[3] - C::new(0.0, 1.0)).norm(), 1e-15);
	Ok(())
}

#[gtest]
fn numerical_approximate_unitarity_does_not_grant_exact_capability() -> Result<()> {
	let matrix = NumericalOperator::from_view(
		faer::Mat::from_fn(2, 2, |r, c| {
			C::new(if r == c { 1.0 + 1e-9 } else { 0.0 }, 0.0)
		})
		.as_ref(),
		MatrixPolicy::default(),
	)?;
	expect_true!(matrix.check_unitary(1e-7, MatrixPolicy::default()).is_ok());
	let mut b = QuantumRegionBuilder::new(1, 0)?;
	b.numerical(matrix, &[b.qubit(0)?], &[])?;
	expect_true!(b.finish()?.into_unitary().is_err());
	Ok(())
}

#[gtest]
fn channels_are_effectful_and_completeness_is_checked() -> Result<()> {
	let identity = BoundGate::Id.matrix(MatrixPolicy::default())?;
	let mut b = QuantumRegionBuilder::new(1, 0)?;
	let q = b.qubit(0)?;
	expect_true!(
		b.channel(vec![identity.clone(), identity.clone()], &[q], 1e-12)
			.is_err()
	);
	b.gate(Gate::X, &[q], &[])?;
	b.channel(vec![identity], &[q], 1e-12)?;
	b.gate(Gate::X, &[q], &[])?;
	let (p, _) = b.finish()?.optimize_exact()?;
	expect_eq!(p.schedule().len(), 3);
	let (bound, _) = p.bind(&[])?.fuse(FusionOptions::default())?;
	expect_eq!(bound.instructions().len(), 3);
	expect_true!(bound.requires_density_matrix());
	Ok(())
}

#[gtest]
fn union_fusion_preserves_ordered_operands_and_signed_controls() -> Result<()> {
	let mut builder = QuantumRegionBuilder::new(4, 0)?;
	let q0 = builder.qubit(0)?;
	let q1 = builder.qubit(1)?;
	let q2 = builder.qubit(2)?;
	let q3 = builder.qubit(3)?;
	builder.gate(Gate::H, &[q3], &[])?;
	builder.gate(Gate::Y, &[q1], &[Control::new(q3, ControlState::Zero)])?;
	builder.gate(Gate::Phase(Angle::radians(0.37)?), &[q2], &[])?;
	builder.gate(Gate::X, &[q0], &[Control::new(q1, ControlState::One)])?;
	let original = builder.finish()?.bind(&[])?;
	let (fused, report) = original.clone().fuse(FusionOptions::default())?;
	expect_eq!(report.after_operations, 1);
	if let Operation::Numerical {
		targets, controls, ..
	} = fused.instructions()[0].operation()
	{
		expect_eq!(targets.as_ref(), &[q3, q1, q2, q0]);
		expect_true!(controls.is_empty());
	} else {
		fail!("expected union matrix")?;
	}
	let (error, column) = worst_column_instructions(
		original.num_qubits(),
		original.instructions(),
		fused.instructions(),
	)?;
	expect_lt!(error, 1e-13, "column {column}");
	Ok(())
}

#[gtest]
fn both_passes_preserve_conditional_complex_phase_and_leave_explicit_phases_separate() -> Result<()>
{
	let mut builder = QuantumRegionBuilder::new(2, 0)?;
	let q = builder.qubit(0)?;
	let negative = [Control::new(builder.qubit(1)?, ControlState::Zero)];
	builder.gate(Gate::Rz(Angle::pi(2, 1)?), &[q], &negative)?;
	let h = builder.gate(Gate::H, &[q], &negative)?;
	let phase = builder.global_phase(Angle::pi(1, 3)?, &negative)?;
	let y = builder.gate(Gate::Ry(Angle::pi(1, 7)?), &[q], &negative)?;
	builder.depend(h, phase)?;
	builder.depend(phase, y)?;
	builder.gate(
		Gate::U {
			theta: Angle::pi(1, 2)?,
			phi: Angle::pi(0, 1)?,
			lambda: Angle::pi(1, 1)?,
		},
		&[q],
		&negative,
	)?;
	let input = builder.finish()?.bind(&[])?;
	let original = input.clone().plan()?;
	let (portable, report) = input.clone().fuse(FusionOptions::default())?;
	expect_eq!(report.rewrites.len(), 2);
	let target = OptimizationTarget::once(
		DeploymentSnapshot::new(DeploymentKind::StateVector, 2, false, false, false, 0, 1, 4)?,
		CostProfile::NativeV2(NativeWeights::default()),
	)?;
	let terminal = input.optimize_for(&target)?;
	expect_eq!(terminal.report().fused_windows(), 1);
	for instructions in [portable.instructions(), terminal.instructions()] {
		let [a, p, b] = instructions else {
			return fail!("expected one product on each side of the phase");
		};
		expect_eq!(p.id(), phase);
		expect_true!(matches!(p.operation(), Operation::GlobalPhase { .. }));
		for item in [a, b] {
			expect_true!(matches!(item.operation(), Operation::Numerical { .. }));
			expect_eq!(item.operation().operands().controls(), &negative);
		}
		let (error, column) = worst_column_instructions(
			original.num_qubits(),
			original.instructions(),
			instructions,
		)?;
		expect_lt!(error, 1e-13, "column {column}");
	}
	Ok(())
}

#[gtest]
fn bound_parity_keeps_adjoint_rotation_angles_with_their_occurrences() -> Result<()> {
	let mut builder = QuantumRegionBuilder::new(2, 0)?;
	for (wire, denominator) in [(0, 2), (1, 4)] {
		builder.gate(
			Gate::Rz(Angle::pi(1, denominator)?),
			&[builder.qubit(wire)?],
			&[],
		)?;
	}
	let ideal = builder.finish()?.into_unitary()?.adjoint()?.into_program();
	let input = ideal.clone().bind(&[])?;
	let (candidate, report) =
		ideal.parity_bound_candidate_from(&input, 0, ParityOptions::default(), 8)?;
	expect_eq!(report.claim().kind(), PassClaim::ExactReplayed);
	let (error, _) = worst_column(&input.plan()?, &candidate.plan()?)?;
	expect_lt!(error, 2e-12);
	Ok(())
}

#[gtest]
fn commuting_fusion_inversions_preserve_phase_in_every_control_sector() -> Result<()> {
	let angle = Angle::pi(1, 3)?;
	for (first, second, state) in [
		(Gate::X, Gate::Rx(angle.clone()), ControlState::Zero),
		(Gate::Y, Gate::Ry(angle.clone()), ControlState::Zero),
		(Gate::S, Gate::Rz(angle.clone()), ControlState::Zero),
		(Gate::H, Gate::X, ControlState::One),
	] {
		let mut builder = QuantumRegionBuilder::new(2, 0)?;
		let q = builder.qubit(0)?;
		let c = builder.qubit(1)?;
		builder.global_phase(angle.clone(), &[])?;
		let a = builder.gate(first, &[q], &[Control::new(c, ControlState::Zero)])?;
		let b = builder.gate(second, &[q], &[Control::new(c, state)])?;
		let source = builder.finish()?.bind(&[])?;
		let [phase, earlier, later] = source.instructions() else {
			return fail!("expected a global phase and two controlled gates");
		};
		let order = VerifiedFusionOrder::verify(
			&source,
			&[phase.id(), b, a],
			vec![phase.clone(), later.clone(), earlier.clone()],
			vec![
				DependencyEdge {
					before: b,
					after: a,
					kind: DependencyKind::Quantum
				};
				2
			],
			source.provenance_arc().clone(),
		)?;
		let result = source.clone().into_fused(order)?;
		verify_eq!(result.instructions().get(1).map(Instruction::id), Some(b))?;
		let (error, column) =
			worst_column_instructions(2, source.instructions(), result.instructions())?;
		expect_lt!(error, 1e-14, "column {column}");
	}
	Ok(())
}

#[gtest]
fn exact_rewrite_can_reverse_source_ids_before_fusion_without_losing_phase() -> Result<()> {
	let mut builder = QuantumRegionBuilder::new(2, 0)?;
	let q = builder.qubit(0)?;
	let negative = [Control::new(builder.qubit(1)?, ControlState::Zero)];
	builder.global_phase(Angle::pi(1, 7)?, &[])?;
	builder.gate(Gate::H, &[q], &negative)?;
	let b = builder.gate(Gate::X, &[q], &negative)?;
	let ideal = builder.finish()?;
	let source = ideal.clone().bind(&[])?;
	let [phase, h, x] = ideal.occurrences().as_slice() else {
		return fail!("expected a global phase and controlled H and X");
	};

	// X H = H Z exactly. Reuse X's occurrence for Z and move it before H.
	let mut z = x.clone();
	let SemanticOperation::Gate { gate, .. } = &mut z.operation else {
		return fail!("expected X");
	};
	*gate = Gate::Z;
	let exact = QuantumRegion::from_parts(
		ideal.owner(),
		2,
		0,
		vec![],
		vec![phase.clone(), z, h.clone()],
		vec![],
		ideal.limits(),
		ideal.provenance_arc().clone(),
	)?
	.bind(&[])?;
	source.check_exact_rewrite(
		exact.instructions(),
		exact.dependencies(),
		exact.provenance(),
	)?;
	verify_ne!(source.source_snapshot_id(), exact.source_snapshot_id())?;
	verify_eq!(exact.instructions().get(1).map(Instruction::id), Some(b))?;
	let (fused, report) = exact.clone().fuse(FusionOptions::default())?;
	verify_eq!(report.rewrites.len(), 1)?;
	for published in [exact.instructions(), fused.instructions()] {
		let (error, column) = worst_column_instructions(2, source.instructions(), published)?;
		expect_lt!(error, 1e-14, "column {column}");
	}
	Ok(())
}
