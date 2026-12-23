use googletest::{Result, prelude::*};
use quest_compile::*;

#[gtest]
fn occurrence_estimates_and_distinct_matrix_peaks_treat_aliases_differently() -> Result<()> {
	let mut builder = QuantumRegionBuilder::with_limits(
		1,
		0,
		ProgramLimits {
			max_matrix_bytes: 256,
			..ProgramLimits::default()
		},
	)?;
	let q = builder.qubit(0)?;
	let x = BoundGate::X.matrix(MatrixPolicy::default())?;
	builder.numerical(x.clone(), &[q], &[])?;
	builder.numerical(x, &[q], &[])?;
	let source = builder.finish()?;
	let (_, exact) = source.clone().optimize_exact()?;
	expect_eq!(exact.matrix_bytes, 128);
	expect_eq!(exact.peak_matrix_bytes, 128);
	let (program, report) = source.bind(&[])?.fuse(FusionOptions {
		max_matrix_bytes: 128,
		..FusionOptions::default()
	})?;
	expect_eq!(program.instructions().len(), 1);
	expect_eq!(report.peak_matrix_bytes, 256);
	expect_eq!(report.matrix_bytes, 128);
	let logical = report.logical.ok_or(Error::InvalidId)?;
	expect_eq!(logical.before.matrix_bytes, 256);
	expect_eq!(logical.after.matrix_bytes, 128);
	Ok(())
}

fn local_target(width: usize) -> quest_compile::Result<OptimizationTarget> {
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
		CostProfile::default(),
	)
}

#[gtest]
fn per_order_limit_includes_prior_blocks_on_both_paths() -> Result<()> {
	let mut builder = QuantumRegionBuilder::new(2, 0)?;
	for wire in [0, 1] {
		let q = builder.qubit(wire)?;
		builder.gate(Gate::H, &[q], &[])?;
		builder.gate(Gate::X, &[q], &[])?;
	}
	let source = builder.finish()?.bind(&[])?;
	for (limit, peak, retained) in [
		(383, 0, 0),
		(384, 384, 128),
		(511, 384, 128),
		(512, 512, 256),
	] {
		let (portable, report) = source.clone().fuse(FusionOptions {
			max_qubits: 1,
			max_matrix_bytes: limit,
			..FusionOptions::default()
		})?;
		let terminal = source.clone().schedule_and_fuse(
			TerminalOptions::new(64, 1, 32, limit, 64 * 1024 * 1024)?,
			&local_target(2)?,
			&BudgetLedger::new(OptimizationLimits::default()),
		)?;
		let status = if retained == 256 {
			FusionStatus::Complete
		} else {
			FusionStatus::MatrixBytes
		};
		expect_eq!(portable.matrix_bytes(), retained);
		expect_eq!(terminal.program().matrix_bytes(), portable.matrix_bytes());
		expect_eq!(report.peak_matrix_bytes, peak);
		expect_eq!(terminal.report().peak_matrix_bytes(), peak);
		expect_eq!(report.fusion_status, Some(status));
		expect_eq!(terminal.report().fusion_status(), status);
		expect_eq!(report.matrix_work, retained);
		expect_eq!(terminal.report().matrix_work(), report.matrix_work);
	}
	Ok(())
}

#[gtest]
fn portable_work_exhaustion_preserves_the_verified_prefix() -> Result<()> {
	let mut builder = QuantumRegionBuilder::new(2, 0)?;
	for (gate, wire) in [(Gate::H, 0), (Gate::X, 0), (Gate::Z, 1), (Gate::X, 1)] {
		builder.gate(gate, &[builder.qubit(wire)?], &[])?;
	}
	let source = builder.finish()?.bind(&[])?;
	expect_eq!(FusionOptions::default().max_matrix_work, 10_000_000);
	// A two-dimensional kernel costs 128, a four-dimensional one 1024.
	for (limit, charged, peak, operations) in
		[(127, 0, 0, 4), (1151, 128, 384, 3), (1152, 1152, 1152, 2)]
	{
		let (program, report) = source.clone().fuse(FusionOptions {
			max_matrix_work: limit,
			..FusionOptions::default()
		})?;
		expect_eq!(report.matrix_work, charged);
		expect_eq!(report.peak_matrix_bytes, peak);
		expect_eq!(report.fusion_status, Some(FusionStatus::MatrixWork));
		expect_eq!(program.instructions().len(), operations);
		expect_eq!(program.snapshot_id() == source.snapshot_id(), charged == 0);
		program.plan()?;
	}
	Ok(())
}

#[gtest]
fn witness_projection_and_scoring_are_metered_before_optional_rewrites() -> Result<()> {
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	let q = builder.qubit(0)?;
	for gate in [Gate::H, Gate::X, Gate::Z] {
		builder.gate(gate, &[q], &[])?;
	}
	let source = builder.finish()?.bind(&[])?;
	let (_, ordinary) = source.clone().fuse(FusionOptions::default())?;
	let mut depends = QuantumRegionBuilder::new(1, 0)?;
	let q = depends.qubit(0)?;
	let a = depends.gate(Gate::H, &[q], &[])?;
	let b = depends.gate(Gate::X, &[q], &[])?;
	let c = depends.gate(Gate::Z, &[q], &[])?;
	depends.depend(a, b)?;
	depends.depend(a, c)?;
	let (_, with_edges) = depends
		.finish()?
		.bind(&[])?
		.fuse(FusionOptions::default())?;
	expect_gt!(with_edges.work, ordinary.work);
	expect_eq!(with_edges.matrix_work, ordinary.matrix_work);
	let (prefix, exhausted) = source.fuse(FusionOptions {
		max_provenance_work: ordinary.work.saturating_sub(1),
		..FusionOptions::default()
	})?;
	expect_eq!(exhausted.fusion_status, Some(FusionStatus::ProvenanceWork));
	expect_lt!(exhausted.work, ordinary.work);
	expect_eq!(prefix.instructions().len(), 2);
	prefix.plan()?;
	Ok(())
}

fn four_gates(history_bytes: usize) -> quest_compile::Result<BoundRegion> {
	let mut builder = QuantumRegionBuilder::with_limits(
		1,
		0,
		ProgramLimits {
			max_provenance_bytes: history_bytes,
			..ProgramLimits::default()
		},
	)?;
	let q = builder.qubit(0)?;
	for gate in [Gate::H, Gate::X, Gate::Z, Gate::Y] {
		builder.gate(gate, &[q], &[])?;
	}
	builder.finish()?.bind(&[])
}

#[gtest]
fn history_exhaustion_preserves_products_and_charges_the_attempt() -> Result<()> {
	let (prefix, _) = four_gates(64 * 1024 * 1024)?.fuse(FusionOptions {
		max_matrix_work: 256,
		..FusionOptions::default()
	})?;
	let source = four_gates(prefix.provenance().retained_bytes()?)?;
	let (program, report) = source.clone().fuse(FusionOptions::default())?;
	expect_eq!(report.fusion_status, Some(FusionStatus::ProvenanceBytes));
	expect_eq!(report.rewrites.len(), 2);
	expect_eq!(report.matrix_work, 384);
	expect_eq!(program.instructions().len(), 2);
	let terminal = source.schedule_and_fuse(
		TerminalOptions::default(),
		&local_target(1)?,
		&BudgetLedger::new(OptimizationLimits::default()),
	)?;
	expect_eq!(
		terminal.report().fusion_status(),
		FusionStatus::ProvenanceBytes
	);
	expect_eq!(terminal.report().matrix_work(), 384);
	expect_eq!(terminal.report().fusions(), 2);
	expect_eq!(terminal.program().instructions().len(), 2);
	Ok(())
}

#[gtest]
fn nonfinite_product_releases_its_reservation_but_spends_scalar_work() -> Result<()> {
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	let controls = [Control::new(builder.qubit(0)?, ControlState::Zero)];
	for value in [1e308, 2.0, 0.5] {
		let matrix = NumericalOperator::from_view(
			faer::Mat::from_fn(1, 1, |_, _| num_complex::Complex64::new(value, 0.0)),
			MatrixPolicy::default(),
		)?;
		builder.numerical(matrix, &[], &controls)?;
	}
	let source = builder.finish()?.bind(&[])?;
	let (program, report) = source.clone().fuse(FusionOptions {
		max_matrix_bytes: 64,
		max_matrix_work: 32,
		..FusionOptions::default()
	})?;
	let terminal = source.clone().schedule_and_fuse(
		TerminalOptions::new(64, 1, 32, 64, 64 * 1024 * 1024)?,
		&local_target(1)?,
		&BudgetLedger::new(OptimizationLimits::default()),
	)?;
	expect_eq!(report.matrix_work, 32);
	expect_eq!(terminal.report().matrix_work(), 32);
	expect_eq!(report.peak_matrix_bytes, 256);
	expect_eq!(terminal.report().peak_matrix_bytes(), 256);
	for result in [&program, terminal.program()] {
		expect_eq!(result.instructions().len(), 2);
		expect_eq!(result.matrix_bytes(), 128);
	}
	let (unchanged, exhausted) = source.clone().fuse(FusionOptions {
		max_matrix_work: 31,
		..FusionOptions::default()
	})?;
	expect_eq!(unchanged.snapshot_id(), source.snapshot_id());
	expect_eq!(exhausted.matrix_work, 16);
	expect_eq!(exhausted.fusion_status, Some(FusionStatus::MatrixWork));
	Ok(())
}

#[gtest]
fn rejected_scores_release_bytes_and_keep_the_cost_of_every_attempt() -> Result<()> {
	let source = four_gates(64 * 1024 * 1024)?;
	let rare = OptimizationTarget::new(
		local_target(1)?.deployment(),
		RBig::from_parts_signed(1.into(), 100_000.into()),
		CostProfile::default(),
	)?;
	let budget = BudgetLedger::new(OptimizationLimits::default());
	let terminal = source.clone().schedule_and_fuse(
		TerminalOptions::new(64, 1, 32, 384, 64 * 1024 * 1024)?,
		&rare,
		&budget,
	)?;
	expect_eq!(terminal.program().snapshot_id(), source.snapshot_id());
	expect_eq!(terminal.program().matrix_bytes(), 0);
	expect_eq!(terminal.report().peak_matrix_bytes(), 384);
	expect_eq!(terminal.report().matrix_work(), 384);
	expect_eq!(terminal.report().fusion_status(), FusionStatus::Complete);
	let spent = budget.usage().work;
	expect_gt!(spent, 384);
	drop(terminal);
	expect_eq!(budget.usage().retained_bytes, 0);
	expect_eq!(budget.usage().work, spent);
	Ok(())
}

#[gtest]
fn extension_holds_both_products_until_commit_across_shared_and_separate_inputs() {
	use proptest::{prelude::*, test_runner::TestRunner};
	let result = TestRunner::deterministic().run(
		&(3usize..=12, any::<bool>(), any::<bool>(), any::<bool>()),
		|(count, shared, short_program, short_order)| {
			// Every extension needs two 128-byte buffers even when all
			// source operands borrow a single immutable allocation.
			let source_bytes = if shared {
				128usize
			} else {
				count.saturating_mul(128)
			};
			let room = if short_program { 255 } else { 256 };
			let max_matrix_bytes = if short_order { 255 } else { 256 };
			let mut builder = QuantumRegionBuilder::with_limits(
				1,
				0,
				ProgramLimits {
					max_matrix_bytes: source_bytes.saturating_add(room),
					..ProgramLimits::default()
				},
			)?;
			let q = builder.qubit(0)?;
			let x = BoundGate::X.matrix(MatrixPolicy::default())?;
			for _ in 0..count {
				let factor = if shared {
					x.clone()
				} else {
					BoundGate::X.matrix(MatrixPolicy::default())?
				};
				builder.numerical(factor, &[q], &[])?;
			}
			let input = builder.finish()?.bind(&[])?;
			let (portable, report) = input.clone().fuse(FusionOptions {
				max_matrix_bytes,
				..FusionOptions::default()
			})?;
			let terminal = input.schedule_and_fuse(
				TerminalOptions::new(64, 1, 32, max_matrix_bytes, 64 * 1024 * 1024)?,
				&local_target(1)?,
				&BudgetLedger::new(OptimizationLimits::default()),
			)?;
			let short = short_program || short_order;
			let peak = source_bytes.saturating_add(if short { 128 } else { 256 });
			let outputs = if short { count.saturating_sub(1) } else { 1 };
			prop_assert_eq!(report.peak_matrix_bytes, peak);
			prop_assert_eq!(terminal.report().peak_matrix_bytes(), peak);
			prop_assert_eq!(portable.instructions().len(), outputs);
			prop_assert_eq!(terminal.program().instructions().len(), outputs);
			Ok(())
		},
	);
	expect_true!(result.is_ok(), "{result:?}");
}
