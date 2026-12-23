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
	for (limit, peak, products) in [(383, 0, 0), (384, 384, 1), (511, 384, 1), (512, 512, 2)] {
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
		let status = if products == 2 {
			FusionStatus::Complete
		} else {
			FusionStatus::MatrixBytes
		};
		expect_eq!(portable.matrix_bytes(), products * 128);
		expect_eq!(terminal.program().matrix_bytes(), portable.matrix_bytes());
		expect_eq!(report.peak_matrix_bytes, peak);
		expect_eq!(terminal.report().peak_matrix_bytes(), peak);
		expect_eq!(report.fusion_status, Some(status));
		expect_eq!(terminal.report().fusion_status(), status);
		expect_eq!(report.matrix_work, products * 128);
		expect_eq!(terminal.report().matrix_work(), report.matrix_work);
	}
	Ok(())
}

#[gtest]
fn portable_product_work_stops_before_the_next_kernel_and_preserves_the_verified_prefix()
-> Result<()> {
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
