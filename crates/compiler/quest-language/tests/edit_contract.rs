use googletest::prelude::*;
use quest_language::{
	SourceId, SourceSnapshot,
	semantic::{self, CompileLimits},
	ssa::{LinearType, Type},
	syntax,
};

#[gtest]
fn verified_snapshots_reject_handles_from_other_edit_publications() -> Result<()> {
	let source = SourceSnapshot::new(SourceId::new(1), "snapshot.qasm", "qubit q; h q;");
	let typed = semantic::admit(syntax::parse_source(&source)?, CompileLimits::default())?;
	let original = typed.clone().into_ssa()?;
	let transferred = typed.into_ssa()?;
	expect_eq!(original.snapshot(), transferred.snapshot());
	let block = original
		.blocks()
		.first()
		.ok_or_else(|| std::io::Error::other("entry"))?;
	let handle = original
		.block_handle(block.id)
		.ok_or_else(|| std::io::Error::other("handle"))?;
	expect_true!(original.clone().block(handle).is_some());
	let replacement = original
		.clone()
		.into_unverified()
		.verify(CompileLimits::default())?;
	expect_ne!(replacement.snapshot(), original.snapshot());
	expect_true!(replacement.block(handle).is_none());
	Ok(())
}
#[gtest]
fn allocated_ids_are_owned_unique_and_carry_no_publication_proof() -> Result<()> {
	let source = SourceSnapshot::new(SourceId::new(1), "edit.qasm", "qubit q; h q;");
	let original = semantic::admit(syntax::parse_source(&source)?, CompileLimits::default())?
		.into_ssa()?
		.into_unverified();
	let mut allocator = original.value_allocator(CompileLimits::default())?;
	let a = allocator.allocate(Type::Memory)?;
	let b = allocator.allocate(Type::Memory)?;
	expect_eq!(a.id.owner(), original.id);
	expect_ne!(a.id, b.id);
	let q = allocator.allocate_linear(LinearType::Qubit)?;
	let token = allocator.allocate_linear(LinearType::Order)?;
	expect_eq!(q.id.owner(), original.id);
	expect_ne!(q.id, token.id);
	let mut broken = original.clone();
	broken
		.blocks
		.first_mut()
		.expect("entry block")
		.instructions
		.last_mut()
		.expect("quantum instruction")
		.results
		.push(a);
	expect_true!(broken.verify(CompileLimits::default()).is_err());
	let mut broken = original.clone();
	broken
		.blocks
		.first_mut()
		.or_fail()?
		.instructions
		.last_mut()
		.or_fail()?
		.linear_results
		.push(q);
	expect_true!(broken.verify(CompileLimits::default()).is_err());
	expect_true!(original.verify(CompileLimits::default()).is_ok());
	Ok(())
}

#[gtest]
fn synthetic_oracle_region_is_bounded_owned_and_independently_verified() -> Result<()> {
	let source = SourceSnapshot::new(SourceId::new(8), "oracle-edit.qasm", "qubit q; h q;");
	let mut program = semantic::admit(syntax::parse_source(&source)?, CompileLimits::default())?
		.into_ssa()?
		.into_unverified();
	let mut values = program.value_allocator(CompileLimits::default())?;
	expect_true!(
		program
			.append_oracle_region(5, 0, &mut values, CompileLimits::default())
			.is_err()
	);
	let region = program.append_oracle_region(5, 2, &mut values, CompileLimits::default())?;
	expect_eq!(region.owner(), program.id);
	expect_true!(
		program
			.append_oracle_region(5, 2, &mut values, CompileLimits::default())
			.is_err()
	);
	let verified = program.verify(CompileLimits::default())?;
	expect_eq!(
		verified
			.regions()
			.last()
			.ok_or_else(|| std::io::Error::other("region"))?
			.parameters
			.len(),
		2
	);
	Ok(())
}

#[gtest]
#[expect(
	clippy::arithmetic_side_effects,
	reason = "Independent node count over a fixed four-instruction fixture"
)]
fn synthetic_oracle_checks_all_existing_nodes_before_mutation() -> Result<()> {
	let source = SourceSnapshot::new(
		SourceId::new(9),
		"node-budget.qasm",
		"qubit q; h q; reset q; t q;",
	);
	let mut program = semantic::admit(syntax::parse_source(&source)?, CompileLimits::default())?
		.into_ssa()?
		.into_unverified();
	let mut values = program.value_allocator(CompileLimits::default())?;
	let nodes = program.regions.len()
		+ program
			.blocks
			.iter()
			.map(|block| {
				block.arguments.len()
					+ block.linear_arguments.len()
					+ block.instructions.len()
					+ block
						.instructions
						.iter()
						.map(|item| {
							item.results.len()
								+ item.linear_results.len()
								+ usize::from(item.order.is_some())
						})
						.sum::<usize>()
			})
			.sum::<usize>();
	let width = 1;
	// One region, one memory argument, the qubits and the order token.
	let exact = CompileLimits {
		nodes: nodes + width + 3,
		..CompileLimits::default()
	};
	let short = CompileLimits {
		nodes: exact.nodes - 1,
		..exact
	};
	let before = program.clone();
	expect_true!(
		program
			.append_oracle_region(9, width, &mut values, short)
			.is_err()
	);
	expect_eq!(&program, &before);
	program.append_oracle_region(9, width, &mut values, exact)?;
	program.verify(exact)?;
	Ok(())
}

#[gtest]
fn target_fused_oracle_region_fails_portable_verify_and_passes_verify_target() -> Result<()> {
	let source = SourceSnapshot::new(SourceId::new(11), "target-fused.qasm", "qubit q; h q;");
	let mut program = semantic::admit(syntax::parse_source(&source)?, CompileLimits::default())?
		.into_ssa()?
		.into_unverified();
	let mut values = program.value_allocator(CompileLimits::default())?;
	let region =
		program.append_target_oracle_region(3, 1, &mut values, CompileLimits::default())?;
	expect_eq!(
		program
			.regions
			.get(region.index())
			.map(|item| item.terminal_fused),
		Some(true)
	);
	expect_true!(program.clone().verify(CompileLimits::default()).is_err());
	let target_verified = program.verify_target(CompileLimits::default())?;
	expect_true!(
		target_verified
			.regions()
			.get(region.index())
			.is_some_and(|item| item.terminal_fused)
	);
	expect_true!(
		target_verified
			.regions()
			.get(region.index())
			.is_some_and(|item| item.name.starts_with("__oracle_region_"))
	);
	Ok(())
}

#[gtest]
fn reachability_sets_distinguish_live_and_dead_payloads_oracles_and_resets() -> Result<()> {
	let source = SourceSnapshot::new(
		SourceId::new(12),
		"reach.qasm",
		"def dead_reset(qubit q) { reset q; } qubit q; h q;",
	);
	let mut program = semantic::admit(syntax::parse_source(&source)?, CompileLimits::default())?
		.into_ssa()?
		.into_unverified();
	let mut values = program.value_allocator(CompileLimits::default())?;
	let dead_oracle = program.append_oracle_region(7, 1, &mut values, CompileLimits::default())?;
	expect_eq!(dead_oracle.owner(), program.id);
	let verified = program.verify(CompileLimits::default())?;
	expect_true!(verified.reachable_payloads().is_empty());
	expect_true!(verified.reachable_oracles().is_empty());
	expect_false!(verified.reachable_reset());

	let live_source = SourceSnapshot::new(SourceId::new(13), "live.qasm", "qubit q; reset q;");
	let live = semantic::admit(
		syntax::parse_source(&live_source)?,
		CompileLimits::default(),
	)?
	.into_ssa()?;
	expect_true!(live.reachable_reset());
	Ok(())
}
