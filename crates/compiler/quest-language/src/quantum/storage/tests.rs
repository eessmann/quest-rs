//! Exercise live allocation identities through the retained storage walk.
use crate::{
	KrausChannel, MatrixPolicy, NumericalOperator, QuantumPayload,
	quantum::RetainedStorage,
	semantic::CompileLimits,
	ssa::{
		self, Captures, CoherentBody, LinearType, RoutineBody, RoutineKind, RoutineProgram, Type,
	},
};
use googletest::prelude::*;
use num_complex::Complex64;

fn empty() -> Result<RoutineProgram> {
	let limits = CompileLimits::default();
	let mut program = RoutineProgram::with_capacity(1, 0, 0, limits)?;
	let order = program
		.value_allocator(limits)?
		.allocate_linear(LinearType::Order)?;
	program.routines.push(ssa::Routine {
		id: program.entry,
		name: String::new(),
		parameters: vec![],
		result: Type::Void,
		kind: RoutineKind::Unitary,
		body: RoutineBody::Coherent(CoherentBody {
			linear_outputs: vec![order.id],
			linear_arguments: vec![order],
			..Default::default()
		}),
	});
	Ok(program)
}

fn identity() -> Result<NumericalOperator> {
	Ok(NumericalOperator::from_fn(
		2,
		MatrixPolicy::default(),
		|i, j| Complex64::from(f64::from(i == j)),
	)?)
}

#[gtest]
fn one_live_bank_per_snapshot_includes_inactive_channels_and_shares_direct_allocations()
-> Result<()> {
	let limits = CompileLimits::default();
	let shared = identity()?;
	let independent = identity()?;
	let padded = shared.bytes();
	let channel = KrausChannel::new(vec![shared.clone()], -0.0, MatrixPolicy::default())?;
	let bank = Captures {
		quantum: [
			(
				7,
				QuantumPayload::Matrix {
					matrix: shared.clone(),
					control_states: [true, false].into(),
				},
			),
			(20, QuantumPayload::Channel(channel)),
		]
		.into_iter()
		.collect::<std::collections::BTreeMap<_, _>>()
		.into(),
		..Default::default()
	};
	let candidate = empty()?;
	let first = candidate
		.clone()
		.verify_with_captures(bank.clone(), limits)?;
	let second = candidate.verify_with_captures(bank, limits)?;
	let mut storage = RetainedStorage::default();
	expect_eq!(
		storage
			.publication(&first, padded, limits, None, std::iter::empty(), None)?
			.0,
		first.retained_bytes()
	);
	expect_eq!(
		storage
			.publication(
				&first.clone(),
				padded,
				limits,
				None,
				std::iter::empty(),
				None
			)?
			.0,
		0
	);
	expect_eq!(
		storage
			.publication(&second, padded, limits, None, std::iter::empty(), None)?
			.0,
		second.retained_bytes().checked_sub(padded).or_fail()?
	);
	expect_eq!(storage.matrix(&shared)?, 0);
	expect_eq!(storage.matrix(&independent)?, padded);
	expect_eq!(storage.matrix_bytes(), padded.checked_mul(2).or_fail()?);
	let mut reverse = RetainedStorage::default();
	reverse.matrix(&shared)?;
	expect_eq!(
		reverse
			.publication(&first, padded, limits, None, std::iter::empty(), None)?
			.0,
		first.retained_bytes().checked_sub(padded).or_fail()?
	);
	Ok(())
}

#[gtest]
fn rejected_work_matrix_or_storage_growth_rolls_back_before_retry() -> Result<()> {
	let matrix = identity()?;
	let existing = identity()?;
	let bank = Captures {
		quantum: std::collections::BTreeMap::from([(
			0,
			QuantumPayload::Matrix {
				matrix: matrix.clone(),
				control_states: [].into(),
			},
		)])
		.into(),
		..Default::default()
	};
	let limits = CompileLimits::default();
	let owner = empty()?.verify_with_captures(bank, limits)?;
	let mut storage = RetainedStorage::default();
	storage.matrix(&existing)?;
	let maximum = existing.bytes().checked_add(matrix.bytes()).or_fail()?;
	let (_, remaining) = RetainedStorage::default().publication(
		&owner,
		maximum,
		limits,
		None,
		std::iter::empty(),
		None,
	)?;
	let exact = CompileLimits {
		nodes: limits.nodes.checked_sub(remaining.nodes).or_fail()?,
		storage_bytes: limits
			.storage_bytes
			.checked_sub(remaining.storage_bytes)
			.or_fail()?,
		..limits
	};
	expect_gt!(exact.storage_bytes, owner.retained_bytes());
	expect_gt!(exact.nodes, 0);
	expect_true!(
		storage
			.publication(
				&owner,
				maximum.checked_sub(1).or_fail()?,
				limits,
				None,
				std::iter::empty(),
				None
			)
			.is_err()
	);
	expect_true!(
		storage
			.publication(
				&owner,
				maximum,
				CompileLimits {
					nodes: exact.nodes.saturating_sub(1),
					..limits
				},
				None,
				std::iter::empty(),
				None
			)
			.is_err()
	);
	expect_true!(
		storage
			.publication(
				&owner,
				maximum,
				CompileLimits {
					storage_bytes: exact.storage_bytes.saturating_sub(1),
					..limits
				},
				None,
				std::iter::empty(),
				None
			)
			.is_err()
	);
	expect_eq!(storage.matrix_bytes(), existing.bytes());
	expect_eq!(
		storage
			.publication(&owner, maximum, exact, None, std::iter::empty(), None)?
			.0,
		owner.retained_bytes()
	);
	expect_eq!(storage.matrix_bytes(), maximum);
	Ok(())
}

#[cfg(feature = "templates")]
#[gtest]
fn independently_linked_handles_pay_once_for_shared_source_text() -> Result<()> {
	use crate::{
		SourceId, SourceMap, SourceSnapshot, Unitary,
		routine::link::{Files, Linked},
	};
	let limits = CompileLimits::default();
	let source = || -> Result<_> {
		let mut sources = SourceMap::default();
		sources.insert(SourceSnapshot::new(
			SourceId::new(0),
			"shared",
			"a".repeat(256 * 1024),
		))?;
		Ok(Files::new(sources, vec![], limits)?.0)
	};
	let handle = |files| -> Result<_> {
		let owner = empty()?.verify(limits)?;
		let id = owner.program().entry;
		Ok(Linked::local(owner)
			.with_files(files)
			.routine::<Unitary>(id)?)
	};
	let shared = source()?;
	let a = handle(shared.clone())?;
	let b = handle(shared)?;
	let independent = handle(source()?)?;
	let mut storage = RetainedStorage::default();
	let budget = CompileLimits {
		storage_bytes: 384 * 1024,
		..limits
	};
	let remaining = a.reserve_import(&mut storage, budget)?;
	verify_true!(independent.reserve_import(&mut storage, remaining).is_err())?;
	b.reserve_import(&mut storage, remaining)?;
	Ok(())
}
