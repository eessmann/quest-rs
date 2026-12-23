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
