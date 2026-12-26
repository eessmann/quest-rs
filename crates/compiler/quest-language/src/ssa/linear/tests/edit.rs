use super::{Ids, K, LinearType, ProgramId, Type};
use crate::{semantic::CompileLimits, ssa::linear::Order};
use googletest::prelude::*;

#[gtest]
fn classical_and_linear_values_share_a_budget_but_keep_distinct_fresh_ids() -> Result<()> {
	let ids = Ids(ProgramId::fresh()?);
	let qubit = |i| ids.def(i, LinearType::Qubit);
	let mut reset = ids.op(K::Reset, &[1], vec![qubit(2)]);
	reset.order = Some(Order {
		input: ids.linear(0),
		output: ids.linear(1_000_000),
	});
	let program = ids.program(
		&[1],
		vec![ids.allocate(0, qubit(1)), reset],
		&[2, 1_000_000],
	);
	// Five existing definitions and three more fit this transaction.
	let mut ids = program.value_allocator(CompileLimits {
		nodes: 8,
		..CompileLimits::default()
	})?;
	let fresh = ids.allocate_linear(LinearType::Qubit)?;
	verify_eq!(fresh.id.owner(), program.id)?;
	verify_that!(fresh.id.index(), gt(1_000_000))?;
	verify_eq!(ids.allocate(Type::Memory)?.id.index(), 1)?;
	verify_ne!(fresh.id, ids.allocate_linear(LinearType::Order)?.id)?;
	verify_true!(ids.allocate(Type::Memory).is_err())?;
	verify_true!(ids.allocate_linear(LinearType::Qubit).is_err())
}

#[gtest]
fn a_synthetic_oracle_admits_its_whole_interface_before_mutation() -> Result<()> {
	let ids = Ids(ProgramId::fresh()?);
	let mut program = ids.program(&[3], vec![ids.allocate(0, ids.register(1, 3))], &[1, 0]);
	// Five original nodes. A region, memory, two qubits and order add five.
	let limits = CompileLimits {
		nodes: 10,
		qubits: 5,
		slots: 3,
		blocks: 2,
		..CompileLimits::default()
	};
	let mut values = program.value_allocator(limits)?;
	let before = program.clone();
	for short in [
		CompileLimits { nodes: 9, ..limits },
		CompileLimits {
			qubits: 4,
			..limits
		},
		CompileLimits { slots: 2, ..limits },
		CompileLimits {
			blocks: 1,
			..limits
		},
		CompileLimits {
			storage_bytes: 1,
			..limits
		},
	] {
		verify_true!(
			program
				.append_oracle_region(5, 2, &mut values, short)
				.is_err()
		)?;
		verify_eq!(&program, &before)?;
	}
	verify_true!(
		program
			.append_oracle_region(5, 0, &mut values, limits)
			.is_err()
	)?;
	let mut target = program.clone();
	let mut other = target.value_allocator(limits)?;
	target.append_target_oracle_region(5, 2, &mut other, limits)?;
	verify_true!(target.clone().verify(limits).is_err())?;
	target.verify_target(limits)?;

	let region = program.append_oracle_region(5, 2, &mut values, limits)?;
	verify_true!(
		program
			.append_oracle_region(5, 2, &mut values, CompileLimits::default())
			.is_err()
	)?;
	let verified = program.verify(limits)?;
	let entry = verified.regions().get(region.index()).or_fail()?.entry;
	let interface = verified.blocks().get(entry.index()).or_fail()?;
	verify_eq!(interface.linear_arguments.len(), 3)?;
	verify_eq!(
		interface.linear_outputs,
		interface
			.linear_arguments
			.iter()
			.map(|v| v.id)
			.collect::<Vec<_>>()
	)
}
