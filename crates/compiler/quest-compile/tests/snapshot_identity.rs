#[cfg(test)]
mod snapshot_tests {
	use googletest::{Result, prelude::*};
	use quest_compile::*;
	#[gtest]
	fn unchanged_passes_preserve_the_executable_snapshot() -> Result<()> {
		let mut builder = QuantumRegionBuilder::new(1, 0)?;
		builder.gate(Gate::H, &[builder.qubit(0)?], &[])?;
		let source = builder.finish()?;
		let original = source.snapshot_id();
		let (ideal, exact) = source.optimize_exact()?;
		expect_eq!(ideal.snapshot_id(), original);
		expect_eq!(exact.claim().kind(), PassClaim::Unchanged);
		expect_eq!(exact.claim().input(), OptimizerSnapshot::Region(original));
		expect_eq!(exact.claim().output(), exact.claim().input());
		let bound = ideal.bind(&[])?;
		let input = bound.snapshot_id();
		let (fused, fusion) = bound.fuse(FusionOptions::default())?;
		expect_eq!(fused.source_bound_snapshot_id(), input);
		expect_eq!(fusion.claim().kind(), PassClaim::Unchanged);
		expect_eq!(fusion.claim().input(), OptimizerSnapshot::Bound(input));
		expect_eq!(fusion.claim().output(), OptimizerSnapshot::Bound(input));
		Ok(())
	}

	#[gtest]
	fn independently_published_rewrites_get_distinct_snapshot_tokens() -> Result<()> {
		let mut builder = QuantumRegionBuilder::new(1, 0)?;
		let qubit = builder.qubit(0)?;
		builder.gate(Gate::H, &[qubit], &[])?;
		builder.gate(Gate::H, &[qubit], &[])?;
		let original = builder.finish()?;
		let clone = original.clone();
		expect_eq!(original.snapshot_id(), clone.snapshot_id());
		let (left, exact) = clone.optimize_exact()?;
		expect_eq!(exact.claim().kind(), PassClaim::ExactAlgebra);
		expect_eq!(
			exact.claim().input(),
			OptimizerSnapshot::Region(original.snapshot_id())
		);
		expect_eq!(
			exact.claim().output(),
			OptimizerSnapshot::Region(left.snapshot_id())
		);
		let right = original.clone().optimize_exact()?.0;
		expect_ne!(left.snapshot_id(), right.snapshot_id());
		expect_ne!(left.snapshot_id(), original.snapshot_id());
		let first_bound = original.clone().bind(&[])?;
		let second_bound = original.clone().bind(&[])?;
		expect_eq!(first_bound.source_snapshot_id(), original.snapshot_id());
		expect_ne!(first_bound.snapshot_id(), second_bound.snapshot_id());
		let bound_clone = first_bound.clone();
		expect_eq!(first_bound.snapshot_id(), bound_clone.snapshot_id());
		let (fused, fusion) = bound_clone.fuse(FusionOptions::default())?;
		expect_eq!(fusion.claim().kind(), PassClaim::NumericalRounding);
		expect_eq!(
			fusion.claim().input(),
			OptimizerSnapshot::Bound(first_bound.snapshot_id())
		);
		expect_eq!(
			fusion.claim().output(),
			OptimizerSnapshot::Fused(fused.snapshot_id())
		);
		expect_eq!(fused.source_bound_snapshot_id(), first_bound.snapshot_id());
		expect_eq!(
			first_bound.source_snapshot_id(),
			fused.source_region_snapshot_id()
		);
		Ok(())
	}

	#[gtest]
	fn portable_bound_rewrite_keeps_the_source_bindings_and_links_the_result() -> Result<()> {
		let mut builder = QuantumRegionBuilder::new(1, 0)?;
		let q = builder.qubit(0)?;
		let p = builder.parameter("theta")?;
		builder.gate(Gate::H, &[q], &[])?;
		builder.gate(Gate::H, &[q], &[])?;
		builder.gate(Gate::Rz(Angle::parameter(p)?), &[q], &[])?;
		let source = builder.finish()?;
		let ideal = source.snapshot_id();
		let bound = source.bind(&[(p, 0.25)])?;
		let input = bound.snapshot_id();
		let outcome = PortableOptimizer::from_bound(bound, PortableOptions::default())?
			.search(BeamOptions::default())?;
		let result = outcome.value();
		expect_eq!(result.instructions().len(), 1);
		expect_eq!(result.source_snapshot_id(), ideal);
		expect_eq!(result.binding_storage().get(&p), Some(&0.25));
		expect_ne!(result.snapshot_id(), input);
		expect_eq!(outcome.claim().input(), OptimizerSnapshot::Bound(input));
		expect_eq!(
			outcome.claim().output(),
			OptimizerSnapshot::Bound(result.snapshot_id())
		);
		expect_eq!(outcome.claim().kind(), PortableClaimKind::ExactAlgebra);
		Ok(())
	}
}
