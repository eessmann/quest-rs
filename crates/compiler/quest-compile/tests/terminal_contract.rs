use googletest::{Result, prelude::*};
use quest_compile::*;

fn ledger() -> BudgetLedger {
	BudgetLedger::new(OptimizationLimits::default())
}
fn target(width: usize) -> quest_compile::Result<OptimizationTarget> {
	OptimizationTarget::once(
		DeploymentSnapshot::new(
			DeploymentKind::StateVector,
			width,
			false,
			false,
			false,
			0,
			1,
			1 << width,
		)?,
		CostProfile::NativeV2(quest_compile::NativeWeights::default()),
	)
}
fn optimize_bound(bound: BoundRegion, options: TargetOptions) -> Result<TargetRegion> {
	Ok(bound.optimize_for_with(options).map_err(|err| match err {
		CompilerError::Semantic(e) => e,
		_ => Error::Unsupported("target optimize failed"),
	})?)
}

#[gtest]
fn explicit_edges_contract_in_order_and_crossing_edges_retain_their_kind() -> Result<()> {
	let mut b = QuantumRegionBuilder::new(2, 0)?;
	let a = b.gate(Gate::H, &[b.qubit(0)?], &[])?;
	let middle = b.gate(Gate::X, &[b.qubit(0)?], &[])?;
	let c = b.gate(Gate::Z, &[b.qubit(1)?], &[])?;
	b.depend(a, middle)?;
	b.depend(a, c)?;
	let input = b.finish()?.bind(&[])?;
	// The ordinary projection checker has no factor witness.
	expect_true!(
		validate_mandatory_projection(
			input.dependencies(),
			&[(a, Some(a)), (middle, Some(a)), (c, Some(a))],
			&[],
			&ledger(),
		)
		.is_err()
	);
	for width in [1, 2] {
		let (portable, _) = input.clone().fuse(FusionOptions {
			max_qubits: width,
			..FusionOptions::default()
		})?;
		let opts = TargetOptions::default_for(target(2)?).with_terminal(TerminalOptions::new(
			64,
			width,
			32,
			1024 * 1024,
			64 * 1024 * 1024,
		)?);
		let terminal = optimize_bound(input.clone(), opts)?;
		expect_eq!(terminal.report().fused_windows(), 1);
		let expected = if width == 1 {
			vec![a, middle]
		} else {
			vec![a, middle, c]
		};
		for (instructions, deps, prov) in [
			(
				portable.instructions(),
				portable.dependencies(),
				portable.provenance(),
			),
			(
				terminal.instructions(),
				terminal.dependencies(),
				terminal.provenance(),
			),
		] {
			let first = instructions.first().ok_or(Error::InvalidId)?;
			expect_eq!(
				prov.source_leaves(first.provenance(), ExpansionLimits::default())?,
				expected
			);
			if width == 1 {
				expect_eq!(instructions.len(), 2);
				expect_eq!(
					deps,
					&[DependencyEdge {
						before: first.id(),
						after: c,
						kind: DependencyKind::Explicit,
					}]
				);
			} else {
				expect_eq!(instructions.len(), 1);
				expect_true!(deps.is_empty());
			}
		}
	}
	Ok(())
}

#[gtest]
fn terminal_fusion_improves_native_score_and_marks_rounding() -> Result<()> {
	let mut b = QuantumRegionBuilder::new(1, 0)?;
	let q = b.qubit(0)?;
	b.gate(Gate::X, &[q], &[])?;
	b.gate(Gate::Z, &[q], &[])?;
	let bound = b.finish()?.bind(&[])?;
	let snapshot = bound.snapshot_id();
	let outcome = optimize_bound(bound, TargetOptions::default_for(target(1)?))?;
	expect_eq!(outcome.instructions().len(), 1);
	expect_eq!(
		outcome.source_snapshot_id(),
		OptimizerSnapshot::Bound(snapshot)
	);
	expect_eq!(
		outcome.claim().output(),
		OptimizerSnapshot::Target(outcome.snapshot_id())
	);
	expect_eq!(outcome.claim().kind(), PassClaim::NumericalRounding);
	if let Operation::Numerical { matrix, .. } = outcome.instructions()[0].operation() {
		expect_eq!(matrix.view()[(0, 1)].re, 1.0);
		expect_eq!(matrix.view()[(1, 0)].re, -1.0);
	} else {
		fail!("expected full-phase product Z*X")?;
	}
	Ok(())
}

#[gtest]
fn matrix_limit_includes_external_controls() -> Result<()> {
	let mut b = QuantumRegionBuilder::new(5, 0)?;
	let controls = (1..5)
		.map(|i| Ok(Control::new(b.qubit(i)?, ControlState::Zero)))
		.collect::<quest_compile::Result<Vec<_>>>()?;
	let q = b.qubit(0)?;
	b.gate(Gate::H, &[q], &controls)?;
	b.gate(Gate::X, &[q], &controls)?;
	let outcome = optimize_bound(
		b.finish()?.bind(&[])?,
		TargetOptions::default_for(target(5)?),
	)?;
	expect_eq!(outcome.instructions().len(), 2);
	expect_eq!(outcome.claim().kind(), PassClaim::Unchanged);
	Ok(())
}

#[gtest]
fn terminal_fusion_respects_the_source_matrix_budget() -> Result<()> {
	let mut builder = QuantumRegionBuilder::with_limits(
		1,
		0,
		ProgramLimits {
			max_matrix_bytes: 0,
			..ProgramLimits::default()
		},
	)?;
	let q = builder.qubit(0)?;
	builder.gate(Gate::X, &[q], &[])?;
	builder.gate(Gate::Z, &[q], &[])?;
	let outcome = optimize_bound(
		builder.finish()?.bind(&[])?,
		TargetOptions::default_for(target(1)?),
	)?;
	expect_eq!(outcome.instructions().len(), 2);
	expect_eq!(outcome.claim().kind(), PassClaim::Unchanged);
	Ok(())
}

#[gtest]
fn supplied_matrices_have_fixed_schedule_positions_and_can_fuse_with_neighbors() -> Result<()> {
	let mut b = QuantumRegionBuilder::new(2, 0)?;
	let q = b.qubit(0)?;
	let r = b.qubit(1)?;
	b.gate(Gate::H, &[q], &[])?;
	let matrix = BoundGate::X.matrix(MatrixPolicy::default())?;
	b.numerical(matrix, &[r], &[])?;
	b.gate(Gate::H, &[q], &[])?;
	let p = b.finish()?.bind(&[])?;
	let outcome = optimize_bound(p, TargetOptions::default_for(target(2)?))?;
	expect_true!(outcome.is_fused());
	expect_eq!(outcome.instructions().len(), 1);
	Ok(())
}

#[gtest]
fn unknown_mpi_cost_cannot_authorize_changed_dispatches() -> Result<()> {
	let mut b = QuantumRegionBuilder::new(2, 0)?;
	let q = b.qubit(0)?;
	b.gate(Gate::H, &[q], &[])?;
	b.gate(Gate::X, &[q], &[])?;
	let distributed = OptimizationTarget::once(
		DeploymentSnapshot::new(DeploymentKind::StateVector, 2, false, true, false, 0, 2, 2)?,
		CostProfile::NativeV2(quest_compile::NativeWeights::default()),
	)?;
	let p = b.finish()?.bind(&[])?;
	let outcome = optimize_bound(p, TargetOptions::default_for(distributed))?;
	expect_eq!(outcome.report().status(), TerminalStatus::Unscorable);
	expect_false!(outcome.is_fused());
	expect_eq!(outcome.instructions().len(), 2);
	Ok(())
}

#[gtest]
fn deterministic_exhaustion_returns_original_valid_snapshot() -> Result<()> {
	let mut b = QuantumRegionBuilder::new(1, 0)?;
	let q = b.qubit(0)?;
	b.gate(Gate::H, &[q], &[])?;
	b.gate(Gate::X, &[q], &[])?;
	let p = b.finish()?.bind(&[])?;
	let opts = TargetOptions::default_for(target(1)?)
		.with_limits(OptimizationLimits::new(200, 256 * 1024 * 1024)?);
	let result = TargetOptimizer::from_bound(p, opts);
	if let Ok(opt) = result {
		let outcome = opt.optimize().map_err(|_| Error::InvalidId)?;
		expect_eq!(outcome.report().status(), TerminalStatus::WorkLimit);
		expect_le!(outcome.ledger().usage().work, 200);
	}
	Ok(())
}

#[gtest]
fn only_strict_improvement_over_identical_terminal_baseline_is_published() -> Result<()> {
	let mut b = QuantumRegionBuilder::new(2, 0)?;
	b.gate(Gate::H, &[b.qubit(0)?], &[])?;
	b.gate(Gate::H, &[b.qubit(1)?], &[])?;
	b.gate(Gate::X, &[b.qubit(0)?], &[])?;
	let target = target(2)?;
	let opts = TargetOptions::default_for(target.clone()).with_terminal(TerminalOptions::new(
		64,
		1,
		32,
		1024 * 1024,
		64 * 1024 * 1024,
	)?);
	let outcome = optimize_bound(b.finish()?.bind(&[])?, opts)?;
	expect_true!(outcome.report().reordered());
	expect_eq!(outcome.instructions().len(), 2);
	let report = outcome.report();
	expect_eq!(
		target.compare(
			report.after_forecast().ok_or(Error::InvalidId)?,
			report.before_forecast().ok_or(Error::InvalidId)?
		)?,
		CostComparison::Better
	);
	Ok(())
}

#[gtest]
fn expected_executions_and_preparation_can_reject_a_shorter_matrix_program() -> Result<()> {
	let mut b = QuantumRegionBuilder::new(1, 0)?;
	b.gate(Gate::H, &[b.qubit(0)?], &[])?;
	b.gate(Gate::X, &[b.qubit(0)?], &[])?;
	let once = target(1)?;
	let rare = OptimizationTarget::new(
		once.deployment(),
		RBig::from_parts_signed(1.into(), 100_000.into()),
		CostProfile::NativeV2(quest_compile::NativeWeights::default()),
	)?;
	let outcome = optimize_bound(b.finish()?.bind(&[])?, TargetOptions::default_for(rare))?;
	expect_eq!(outcome.instructions().len(), 2);
	expect_eq!(outcome.claim().kind(), PassClaim::Unchanged);
	Ok(())
}

#[gtest]
fn nonfinite_scalar_product_keeps_both_input_occurrences() -> Result<()> {
	let mut b = QuantumRegionBuilder::new(1, 0)?;
	let control = [Control::new(b.qubit(0)?, ControlState::Zero)];
	for value in [1e308, 2.0] {
		let matrix = NumericalOperator::from_view(
			faer::Mat::from_fn(1, 1, |_, _| num_complex::Complex64::new(value, 0.0)),
			MatrixPolicy::default(),
		)?;
		b.numerical(matrix, &[], &control)?;
	}
	let input = b.finish()?.bind(&[])?;
	let (portable, report) = input.clone().fuse(FusionOptions::default())?;
	expect_true!(report.rewrites.is_empty());
	let terminal = optimize_bound(input.clone(), TargetOptions::default_for(target(1)?))?;
	expect_false!(terminal.is_fused());
	for instructions in [portable.instructions(), terminal.instructions()] {
		expect_eq!(instructions.len(), 2);
		for (before, after) in input.instructions().iter().zip(instructions) {
			expect_eq!(before.id(), after.id());
			expect_eq!(before.provenance(), after.provenance());
		}
	}
	Ok(())
}

#[gtest]
fn measurements_and_classical_reads_keep_parallel_dependency_reasons() -> Result<()> {
	let mut b = QuantumRegionBuilder::new(2, 1)?;
	let q = b.qubit(0)?;
	let r = b.qubit(1)?;
	let bit = b.bit(0)?;
	let first = b.gate(Gate::H, &[q], &[])?;
	b.gate(Gate::Z, &[q], &[])?;
	let write = b.measure(q, bit)?;
	let read = b.gate_if(bit, true, Gate::X, &[r], &[])?;
	let overwrite = b.measure(q, bit)?;
	b.depend(first, write)?;
	b.depend(write, read)?;
	b.depend(write, overwrite)?;
	let input = b.finish()?.bind(&[])?;
	let (program, _) = input.clone().fuse(FusionOptions::default())?;
	let terminal = optimize_bound(input, TargetOptions::default_for(target(2)?))?;
	// Native V2 cannot score a read whose path depends on measurement.
	expect_eq!(terminal.report().status(), TerminalStatus::Unscorable);
	expect_false!(terminal.is_fused());
	let [product, a, c, d] = program.instructions() else {
		return fail!("expected a product followed by the three effects");
	};
	expect_eq!([a.id(), c.id(), d.id()], [write, read, overwrite]);
	for (before, after, kind) in [
		(product.id(), write, DependencyKind::Quantum),
		(product.id(), write, DependencyKind::Explicit),
		(write, read, DependencyKind::Classical),
		(write, read, DependencyKind::Explicit),
		(read, overwrite, DependencyKind::Classical),
		(write, overwrite, DependencyKind::Classical),
		(write, overwrite, DependencyKind::Stochastic),
		(write, overwrite, DependencyKind::Explicit),
	] {
		expect_true!(program.dependencies().contains(&DependencyEdge {
			before,
			after,
			kind
		}));
	}
	Ok(())
}
