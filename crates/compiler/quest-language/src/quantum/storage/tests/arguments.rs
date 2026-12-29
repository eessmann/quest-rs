//! Work and scratch for preserving the checked arguments of a finite call.
use crate::{
	Angle, BoundAngleTarget, Routine, Unitary,
	quantum::{Error, Gate, QuantumRegionBuilder, RetainedStorage},
	routine::{BoundInvocation, inspect},
	semantic::CompileLimits,
};
use googletest::prelude::*;

fn rotations(count: usize) -> Result<Routine<Unitary>> {
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	for index in 0..count {
		let theta = Angle::parameter(builder.parameter(format!("theta{index}"))?)?;
		builder.gate(Gate::Rz(theta), &[builder.qubit(0)?], &[])?;
	}
	Ok(Routine::<Unitary>::from_region(
		&builder.finish()?,
		CompileLimits::default(),
	)?)
}

fn allowance(call: &BoundInvocation) -> Result<CompileLimits> {
	let limits = CompileLimits::default();
	let (_, left) = call.retain(&mut RetainedStorage::for_publication(), limits)?;
	Ok(CompileLimits {
		nodes: limits.nodes.checked_sub(left.nodes).or_fail()?,
		storage_bytes: limits
			.storage_bytes
			.checked_sub(left.storage_bytes)
			.or_fail()?,
		..limits
	})
}

#[gtest]
fn equal_rotations_pay_for_their_original_angle_sources() -> Result<()> {
	let routine = rotations(1)?;
	let region = QuantumRegionBuilder::new(1, 0)?.finish()?;
	let wire = [region.qubit(0)?];
	let bind = |angle| inspect::bind(&region, routine.clone(), &wire, &[], &[angle], &[]);
	let literal = bind(Angle::pi(1, 2)?)?;
	let mut source = Angle::pi(1, 32)?;
	for _ in 0..4 {
		source = source.added(&source)?;
	}
	let sum = bind(source)?;
	let (x, rational) = literal.arguments().next().or_fail()?;
	let (y, affine) = sum.arguments().next().or_fail()?;
	verify_eq!(x.to_bits(), y.to_bits())?;
	verify_eq!(x.to_bits(), std::f64::consts::FRAC_PI_2.to_bits())?;
	verify_eq!(
		rational,
		&BoundAngleTarget::RationalPi {
			numerator: 1.into(),
			denominator: 2.into()
		}
	)?;
	verify_eq!(
		affine,
		&BoundAngleTarget::AffinePi {
			radians_numerator: 0.into(),
			radians_denominator: 1.into(),
			pi_numerator: 1.into(),
			pi_denominator: 2.into()
		}
	)?;
	let single = allowance(&literal)?;
	let mut walk = RetainedStorage::for_publication();
	verify_true!(matches!(
		sum.retain(
			&mut walk,
			CompileLimits {
				nodes: single.nodes,
				..CompileLimits::default()
			}
		),
		Err(Error::WorkLimit)
	))?;
	let exact = allowance(&sum)?;
	// Sixteen leaves and fifteen additions instead of one literal.
	verify_eq!(exact.nodes, single.nodes.checked_add(30).or_fail()?)?;
	let (bytes, left) = sum.retain(&mut walk, exact)?;
	expect_gt!(bytes, 0);
	expect_eq!(left.nodes, 0);
	expect_eq!(left.storage_bytes, 0);

	// With no new keys to insert, a refused traversal must allocate nothing.
	let mut result = None;
	let allocations = allocation_counter::measure(|| {
		result = Some(sum.retain(&mut walk, single));
	});
	verify_true!(matches!(result, Some(Err(Error::WorkLimit))))?;
	verify_eq!(allocations.count_total, 0)
}

#[gtest]
fn opaque_arguments_consume_work_for_both_the_source_and_the_bound_target() -> Result<()> {
	let limits = CompileLimits::default();
	let region = QuantumRegionBuilder::new(1, 0)?.finish()?;
	let wire = [region.qubit(0)?];
	let bind = |count| -> Result<_> {
		let actuals = vec![Angle::radians(-0.0)?; count];
		let site = inspect::bind(&region, rotations(count)?, &wire, &[], &actuals, &[])?;
		let mut storage = RetainedStorage::for_publication();
		inspect::retain(site.symbolic(), &mut storage, limits)?;
		Ok((site, storage))
	};
	let (empty, mut storage) = bind(0)?;
	let (_, left) = empty.retain(&mut storage, limits)?;
	let fixed = limits.nodes.checked_sub(left.nodes).or_fail()?;
	for count in 1..=12 {
		let (site, mut storage) = bind(count)?;
		let nodes = fixed
			.checked_add(count.checked_mul(2).or_fail()?)
			.or_fail()?;
		let short = CompileLimits {
			nodes: nodes.checked_sub(1).or_fail()?,
			..limits
		};
		verify_true!(matches!(
			site.retain(&mut storage, short),
			Err(Error::WorkLimit)
		))?;
		let (bytes, left) = site.retain(&mut storage, CompileLimits { nodes, ..limits })?;
		expect_gt!(bytes, 0);
		expect_eq!(left.nodes, 0);
		expect_true!(site.arguments().all(|(value, target)| {
			let bits = (-0.0f64).to_bits();
			value.to_bits() == bits && target == &BoundAngleTarget::DyadicRadians { bits }
		}));
	}
	Ok(())
}

#[gtest]
fn admission_covers_the_full_retain_walk_including_local_matrix_and_angle_scratch() -> Result<()> {
	use crate::{MatrixPolicy, Numerical};
	let limits = CompileLimits::default();
	let matrix = super::identity()?;
	let padded = matrix.bytes();
	let mut b = QuantumRegionBuilder::new(1, 0)?;
	let theta = Angle::parameter(b.parameter("theta")?)?;
	b.gate(Gate::Rz(theta), &[b.qubit(0)?], &[])?;
	b.numerical(matrix, &[b.qubit(0)?], &[])?;
	let routine =
		Routine::<Numerical>::from_region(&b.finish()?, 0., MatrixPolicy::default(), limits)?;
	let region = QuantumRegionBuilder::new(1, 0)?.finish()?;
	let site = inspect::bind(
		&region,
		routine,
		&[region.qubit(0)?],
		&[],
		&[Angle::pi(1, 4)?],
		&[],
	)?;

	let owner = RetainedStorage::for_publication();
	let mut staged = owner.stage();
	let mut left = limits;
	let bytes = site.measure(&mut staged, &mut left)?;
	let alias = site.clone();
	verify_eq!(alias.measure(&mut staged, &mut left)?, 0)?;
	let usage = staged.admit(padded)?;
	let admitted = CompileLimits {
		nodes: usage.walk_work,
		storage_bytes: bytes.checked_add(usage.walk_bytes).or_fail()?,
		..limits
	};
	expect_eq!(usage.matrix_bytes, padded);
	expect_eq!(
		admitted.nodes,
		limits.nodes.checked_sub(left.nodes).or_fail()?
	);
	// All retained storage is already live during the last traversal.
	// Its stack must still fit alongside the local and shared indexes.
	let mut live = RetainedStorage::for_publication();
	let mut retry = |storage_bytes| {
		let mut limits = CompileLimits {
			storage_bytes,
			..admitted
		};
		live.measure_with_limit(padded, |walk| {
			site.measure(walk, &mut limits)?
				.checked_add(alias.measure(walk, &mut limits)?)
				.ok_or(Error::StorageLimit)
		})
	};
	verify_true!(matches!(
		retry(admitted.storage_bytes.checked_sub(1).or_fail()?),
		Err(Error::StorageLimit)
	))?;
	verify_eq!(retry(admitted.storage_bytes)?, bytes)?;
	Ok(())
}

#[gtest]
fn shared_source_trees_charge_each_use_and_reuse_the_walk_scratch() -> Result<()> {
	use proptest::{
		prelude::*,
		test_runner::{Config, RngAlgorithm, TestRng, TestRunner},
	};
	let mut runner = TestRunner::new_with_rng(
		Config {
			cases: 24,
			failure_persistence: None,
			..Config::default()
		},
		TestRng::deterministic_rng(RngAlgorithm::ChaCha),
	);
	// Four sums give at most 31 nodes, within the default exact binding budget.
	runner.run(&prop::collection::vec(any::<bool>(), 1..=4), |steps| {
		check_tree(&steps).map_err(|error| TestCaseError::fail(error.to_string()))
	})?;
	Ok(())
}

fn check_tree(steps: &[bool]) -> Result<()> {
	let leaf = Angle::pi(1, 32)?;
	let mut source = leaf.clone();
	let mut leaves = 1usize;
	for &double in steps {
		source = source.added(if double { &source } else { &leaf })?;
		leaves = leaves
			.checked_add(if double { leaves } else { 1 })
			.or_fail()?;
	}
	let handle = rotations(1)?;
	let region = QuantumRegionBuilder::new(1, 0)?.finish()?;
	let bind = |arg| {
		inspect::bind(
			&region,
			handle.clone(),
			&[region.qubit(0)?],
			&[],
			&[arg],
			&[],
		)
	};
	let literal = bind(leaf)?;
	let site = bind(source)?;
	let single = allowance(&literal)?;
	let exact = allowance(&site)?;
	// A full binary tree adds a leaf and a sum for every additional leaf.
	let extra = leaves
		.checked_sub(1)
		.and_then(|n| n.checked_mul(2))
		.or_fail()?;
	verify_eq!(exact.nodes, single.nodes.checked_add(extra).or_fail()?)?;

	let mut storage = RetainedStorage::for_publication();
	let short = CompileLimits {
		nodes: exact.nodes.checked_sub(1).or_fail()?,
		..exact
	};
	verify_true!(matches!(
		site.retain(&mut storage, short),
		Err(Error::WorkLimit)
	))?;
	let short = CompileLimits {
		storage_bytes: exact.storage_bytes.checked_sub(1).or_fail()?,
		..exact
	};
	verify_true!(matches!(
		site.retain(&mut storage, short),
		Err(Error::StorageLimit)
	))?;
	let (retained, left) = site.retain(&mut storage, exact)?;
	verify_gt!(retained, 0)?;
	verify_eq!(left.nodes, 0)?;
	verify_eq!(left.storage_bytes, 0)?;

	// With every allocation already live, the remaining requirement is the
	// traversal scratch alone. Observe the minimum without assuming a layout.
	let retry = |storage: &mut RetainedStorage, storage_bytes| {
		site.retain(
			storage,
			CompileLimits {
				storage_bytes,
				..exact
			},
		)
	};
	let mut low = 0usize;
	let mut high = exact.storage_bytes;
	while low < high {
		let mid = low.midpoint(high);
		match retry(&mut storage, mid) {
			Ok(_) => high = mid,
			Err(Error::StorageLimit) => low = mid.checked_add(1).or_fail()?,
			Err(err) => return fail!("unexpected scratch error {err}"),
		}
	}
	let short = high.checked_sub(1).or_fail()?;
	verify_true!(matches!(
		retry(&mut storage, short),
		Err(Error::StorageLimit)
	))?;
	let scratch = CompileLimits {
		storage_bytes: high,
		..CompileLimits::default()
	};
	let (added, left) = site.retain(&mut storage, scratch)?;
	verify_eq!(added, 0)?;
	verify_eq!(left.storage_bytes, high)?;
	verify_lt!(left.nodes, scratch.nodes)?;
	verify_eq!(site.clone().retain(&mut storage, left)?.0, 0)
}

#[gtest]
fn equally_large_sums_also_pay_for_their_surviving_formal_coefficients() -> Result<()> {
	let root = rotations(1)?;
	let mut caller = QuantumRegionBuilder::new(1, 0)?;
	let mut inputs = Vec::new();
	let leaf = Angle::pi(1, 32)?;
	let mut constant = leaf.clone();
	let first = caller.parameter("p0")?;
	inputs.push((first, 0.));
	let mut distinct = Angle::parameter(first)?;
	for index in 1..16 {
		let p = caller.parameter(format!("p{index}"))?;
		inputs.push((p, 0.));
		constant = constant.added(&leaf)?;
		distinct = distinct.added(&Angle::parameter(p)?)?;
	}
	let wire = [caller.qubit(0)?];
	let region = caller.finish()?;
	let bind = |actual| inspect::bind(&region, root.clone(), &wire, &[], &[actual], &inputs);
	let literal = allowance(&bind(constant)?)?;
	let site = bind(distinct)?;
	let exact = allowance(&site)?;
	// Both sources have 31 nodes. Each surviving parameter also occurs in
	// two checked coefficient collections.
	verify_eq!(exact.nodes, literal.nodes.checked_add(32).or_fail()?)?;
	let mut storage = RetainedStorage::for_publication();
	let short = CompileLimits {
		nodes: exact.nodes.checked_sub(1).or_fail()?,
		..exact
	};
	verify_true!(matches!(
		site.retain(&mut storage, short),
		Err(Error::WorkLimit)
	))?;
	verify_eq!(site.retain(&mut storage, exact)?.1.nodes, 0)
}
