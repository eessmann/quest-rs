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
		storage.publication(&first, padded, limits)?.0,
		first.retained_bytes()
	);
	expect_eq!(storage.publication(&first.clone(), padded, limits)?.0, 0);
	expect_eq!(
		storage.publication(&second, padded, limits)?.0,
		second.retained_bytes().checked_sub(padded).or_fail()?
	);
	expect_eq!(storage.matrix(&shared)?, 0);
	expect_eq!(storage.matrix(&independent)?, padded);
	expect_eq!(storage.matrix_bytes(), padded.checked_mul(2).or_fail()?);
	let mut reverse = RetainedStorage::default();
	reverse.matrix(&shared)?;
	expect_eq!(
		reverse.publication(&first, padded, limits)?.0,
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
	let (_, remaining) = RetainedStorage::default().publication(&owner, maximum, limits)?;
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
			.publication(&owner, maximum.checked_sub(1).or_fail()?, limits)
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
				}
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
				}
			)
			.is_err()
	);
	expect_eq!(storage.matrix_bytes(), existing.bytes());
	expect_eq!(
		storage.publication(&owner, maximum, exact)?.0,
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

mod arguments;

#[cfg(feature = "templates")]
#[gtest]
fn linked_calls_share_lineage_and_files_before_the_transaction_commits() -> Result<()> {
	use crate::{
		SourceId, SourceMap, SourceSnapshot, Unitary,
		quantum::QuantumRegionBuilder,
		routine::{
			inspect,
			link::{Files, Linked},
		},
	};
	let limits = CompileLimits::default();
	let mut sources = SourceMap::default();
	sources.insert(SourceSnapshot::new(
		SourceId::new(0),
		"gates",
		"gate empty q {}",
	))?;
	let files = Files::new(sources, vec![], limits)?.0;
	let checked = empty()?.verify(limits)?;
	let id = checked.program().entry;
	let root = Linked::local(checked)
		.with_files(files)
		.routine::<Unitary>(id)?;
	let region = QuantumRegionBuilder::new(1, 0)?.finish()?;
	let site = |count| -> Result<_> {
		Ok(inspect::bind(
			&region,
			root.repeat(count)?,
			&[],
			&[],
			&[],
			&[],
		)?)
	};
	let first = site(1)?;
	let next = site(1_000_000)?;
	let mut successive = RetainedStorage::for_publication();
	let (a, remaining) = first.retain(&mut successive, limits)?;
	let (b, expected) = next.retain(&mut successive, remaining)?;
	verify_gt!(b, 0)?;
	verify_lt!(b, a)?;
	verify_eq!(first.clone().retain(&mut successive, limits)?.0, 0)?;

	let mut together = RetainedStorage::for_publication();
	let mut remaining = limits;
	let total = together.measure(|walk| {
		let one = first.measure(walk, &mut remaining)?;
		let two = next.measure(walk, &mut remaining)?;
		one.checked_add(two)
			.ok_or(crate::quantum::Error::StorageLimit)
	})?;
	expect_eq!(total, a.checked_add(b).or_fail()?);
	expect_eq!(remaining, expected);
	expect_eq!(next.retain(&mut together, limits)?.0, 0);
	Ok(())
}

#[gtest]
fn a_late_refusal_discards_all_pending_sites_and_keeps_the_existing_matrix() -> Result<()> {
	use crate::{
		Numerical, Routine,
		quantum::{Error, QuantumRegionBuilder},
		routine::inspect,
	};
	let limits = CompileLimits::default();
	let region = QuantumRegionBuilder::new(1, 0)?.finish()?;
	let inactive = |matrix, count| -> Result<_> {
		let channel = KrausChannel::new(vec![matrix], 0., MatrixPolicy::default())?;
		let bank = Captures {
			quantum: std::collections::BTreeMap::from([(0, QuantumPayload::Channel(channel))])
				.into(),
			..Default::default()
		};
		let checked = empty()?.verify_with_captures(bank, limits)?;
		let view = Routine::<Numerical>::from_verified(&checked, checked.program().entry)?;
		Ok(inspect::bind(
			&region,
			view.repeat(count)?,
			&[],
			&[],
			&[],
			&[],
		)?)
	};
	let existing = identity()?;
	let matrix = identity()?;
	let first = inactive(matrix.clone(), 1)?;
	let shared = inactive(matrix.clone(), 1_000_000)?;
	let other = inactive(identity()?, 0)?;
	let mut control = RetainedStorage::for_publication();
	control.matrix(&existing)?;
	let (one, left) = first.retain(&mut control, limits)?;
	let (two, left) = shared.retain(&mut control, left)?;
	let (three, left) = other.retain(&mut control, left)?;
	let padded = matrix.bytes();
	verify_eq!(three, two.checked_add(padded).or_fail()?)?;
	let expected = one
		.checked_add(two)
		.and_then(|n| n.checked_add(three))
		.or_fail()?;
	let maximum = padded.checked_mul(3).or_fail()?;
	let exact = CompileLimits {
		nodes: limits.nodes.checked_sub(left.nodes).or_fail()?,
		storage_bytes: limits
			.storage_bytes
			.checked_sub(left.storage_bytes)
			.or_fail()?,
		..limits
	};
	let mut live = RetainedStorage::for_publication();
	live.matrix(&existing)?;
	let mut trial = |capacity, mut budget: CompileLimits| {
		live.measure_with_limit(capacity, |walk| {
			[&first, &shared, &other]
				.into_iter()
				.try_fold(0usize, |sum, site| {
					sum.checked_add(site.measure(walk, &mut budget)?)
						.ok_or(Error::StorageLimit)
				})
		})
	};
	let work = CompileLimits {
		nodes: exact.nodes.checked_sub(1).or_fail()?,
		..exact
	};
	let storage = CompileLimits {
		storage_bytes: exact.storage_bytes.checked_sub(1).or_fail()?,
		..exact
	};
	verify_true!(matches!(trial(maximum, work), Err(Error::WorkLimit)))?;
	verify_true!(matches!(trial(maximum, storage), Err(Error::StorageLimit)))?;
	verify_true!(matches!(
		trial(maximum.checked_sub(1).or_fail()?, exact),
		Err(Error::Budget("program matrix bytes"))
	))?;
	verify_eq!(trial(maximum, exact)?, expected)?;
	verify_eq!(live.matrix_bytes(), maximum)?;
	verify_eq!(live.matrix(&existing)?, 0)?;
	verify_eq!(live.matrix(&matrix)?, 0)?;
	let mut reverse = RetainedStorage::for_publication();
	reverse.matrix(&matrix)?;
	verify_eq!(
		first.retain(&mut reverse, limits)?.0,
		one.checked_sub(padded).or_fail()?
	)?;
	verify_eq!(shared.retain(&mut reverse, limits)?.0, two)?;
	verify_eq!(first.symbolic().kind(), RoutineKind::Numerical)
}
