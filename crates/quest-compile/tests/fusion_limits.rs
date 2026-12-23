use googletest::{Result, prelude::*};
use quest_compile::*;

#[gtest]
fn occurrence_estimates_and_distinct_matrix_peaks_treat_aliases_differently() -> Result<()> {
	let mut builder = QuantumRegionBuilder::with_limits(
		1,
		0,
		ProgramLimits { max_matrix_bytes: 256, ..ProgramLimits::default() },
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
