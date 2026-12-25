use super::*;
use quest::Complex64;
use quest_numerics::{SparseFormat, SparseLimits, SparseMatrix};

#[gtest]
fn distributed_matching_owns_and_accounts_partition_scratch() -> Result<()> {
	prepared_source::on_ranks(
		"buffer_reuse::distributed_matching_owns_and_accounts_partition_scratch",
		&[1, 2, 4, 8],
		scratch_is_owned_and_accounted,
	)
}
fn scratch_is_owned_and_accounted(comm: &MpiCommunicator<'_>) -> Result<()> {
	let environment = CollectiveEnvironment::builder(comm)
		.memory_budget(MemoryBudget::new(8 * 1024 * 1024))
		.build()?;
	let matrix = SparseMatrix::from_triplets(
		2,
		2,
		SparseFormat::Csr,
		vec![
			(0, 0, Complex64::new(0.7, 0.1)),
			(1, 0, Complex64::new(-0.2, 0.05)),
			(0, 1, Complex64::new(0.4, -0.2)),
			(1, 1, Complex64::new(-0.1, -0.3)),
		],
		SparseLimits::default(),
	)?;
	let encoding = MatchingEncoding::from_sparse(&matrix, NumericalPolicy::default())?;
	let (rank, ranks) = (usize::try_from(comm.rank())?, usize::try_from(comm.size())?);
	let shard = prepared_source::shard(&encoding, rank, ranks)?;
	let prepare = |width| {
		environment.prepare_matching(
			shard.clone(),
			QubitCount::new(width)?,
			vec![0, 1, 5],
			ExecutionLimits::default(),
		)
	};
	let baseline = environment.view().allocated_bytes();
	let small = prepare(9)?;
	let deployment = small.scratch_deployment();
	expect_eq!(deployment.is_distributed(), comm.size() > 1);
	expect_eq!(
		deployment.local_amplitudes(),
		512_usize.checked_div(ranks).ok_or(quest::Error::Overflow)?
	);

	let small_bytes = environment.view().allocated_bytes();
	drop(small);
	expect_eq!(environment.view().allocated_bytes(), baseline);
	let large = prepare(13)?;
	let large_bytes = environment.view().allocated_bytes();
	expect_gt!(large_bytes, small_bytes);
	drop(large);
	expect_eq!(environment.view().allocated_bytes(), baseline);
	{
		let mut prepared = prepare(6)?;
		reuse_scratch(&environment, &mut prepared, &encoding)?;
	}
	expect_eq!(environment.view().allocated_bytes(), baseline);
	Ok(())
}

/// The fused and the scalar kernel share the owned scratch, in either order. Color
/// target 5 is in the rank prefix, where native Hadamards use MPI scratch themselves.
fn reuse_scratch<'comm, 'runtime>(
	environment: &CollectiveEnvironment<'comm, 'runtime>,
	prepared: &mut PreparedMatching<'_, 'comm, 'runtime>,
	encoding: &MatchingEncoding,
) -> Result<()> {
	let count = QubitCount::new(6)?;
	let mut register = environment.state_vector_local(count)?;
	if environment.communicator().size() > 1 {
		expect_le!(register.deployment().local_amplitudes(), 32);
	}
	for scalar_first in [false, true] {
		let mut scalar = scalar_first;
		prepared_source::differential(
			&mut register,
			(
				count,
				&[0, 1, 5],
				[
					Controls::NONE,
					Controls::new(1 << 3, 0)?,
					Controls::new(1 << 3, 1 << 3)?,
				],
			),
			|block, adjoint| encoding.apply_reference(block, adjoint, NumericalPolicy::default()),
			|| environment.view().allocated_bytes(),
			|register, adjoint, controls| {
				if scalar {
					prepared.apply_scalar(register, adjoint, controls)?;
				} else {
					prepared.apply(register, adjoint, controls)?;
				}
				scalar = !scalar;
				Ok(())
			},
			|()| Ok(()),
		)?;
	}
	Ok(())
}
