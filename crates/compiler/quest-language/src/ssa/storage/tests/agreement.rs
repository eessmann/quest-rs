//! The agreement boundary never hands a caller the bytes of a detached owner.
use crate::{
	Angle, Numerical, Routine, Unitary,
	quantum::ControlState::{One, Zero},
	routine::inspect::{Checked, Digest},
	semantic::CompileLimits,
	ssa::{RoutineAngle, VerifiedRoutineProgram},
};
use googletest::prelude::*;

fn digest<'a>(roots: impl IntoIterator<Item = Checked<'a>>) -> Result<([u8; 32], usize, usize)> {
	let mut hash = Digest::default();
	let (length, remaining) = hash.checked(roots, CompileLimits::default())?;
	Ok((hash.finalize(), length, remaining.nodes))
}

fn phase(angle: Angle) -> Result<VerifiedRoutineProgram> {
	super::call(vec![RoutineAngle::Expression(angle)])
}

fn selected(owner: &VerifiedRoutineProgram) -> Result<Routine<Unitary>> {
	Ok(Routine::from_verified(
		owner,
		owner.program().routine_id(1),
	)?)
}

#[gtest]
fn agreement_distinguishes_publications_and_detached_modifiers_without_expanding() -> Result<()> {
	fn together<K: crate::routine::Coherent>(
		program: &VerifiedRoutineProgram,
		handle: &Routine<K>,
	) -> Result<([u8; 32], usize, usize)> {
		digest([Checked::program(program), Checked::routine(handle)])
	}
	let limits = CompileLimits::default();
	let owner = phase(Angle::pi(1, 4)?)?;
	let other = phase(Angle::pi(1, 4)?)?;
	let shared_bank = owner
		.program()
		.clone()
		.verify_with_captures(owner.captures().clone(), limits)?;
	let first = selected(&owner)?.controlled(&[Zero, One], limits)?;
	let second = selected(&other)?.controlled(&[Zero, One], limits)?;
	let base = together(&owner, &first)?;
	verify_eq!(base, together(&other, &second)?)?;
	verify_ne!(base.0, together(&shared_bank, &first)?.0)?;
	verify_ne!(base.0, together(&owner, &first.adjoint())?.0)?;
	verify_ne!(
		base.0,
		together(&owner, &selected(&owner)?.controlled(&[One, Zero], limits)?)?.0
	)?;
	let weaker: Routine<Numerical> = first.clone().into();
	verify_ne!(base.0, together(&owner, &weaker)?.0)?;
	for count in [0, 65, 1_000_000] {
		let repeated = together(&owner, &first.repeat(count)?)?;
		verify_ne!(base.0, repeated.0)?;
		verify_eq!((base.1, base.2), (repeated.1, repeated.2))?;
	}
	Ok(())
}

#[gtest]
fn agreement_binds_both_the_original_expression_and_the_transferred_call() -> Result<()> {
	use crate::{
		quantum::{Control, QuantumRegionBuilder},
		routine::inspect::bind,
	};
	let limits = CompileLimits::default();
	let mut child = QuantumRegionBuilder::new(2, 0)?;
	let theta = child.parameter("theta")?;
	child.global_phase(Angle::parameter(theta)?, &[])?;
	let handle = Routine::<Unitary>::from_region(&child.finish()?, limits)?
		.controlled(&[One], limits)?
		.adjoint()
		.repeat(65)?;
	let build =
		|reverse: bool, source: usize, value: f64, handle: &Routine<Unitary>| -> Result<_> {
			let mut caller = QuantumRegionBuilder::new(4, 0)?;
			let x = caller.parameter("x")?;
			let y = caller.parameter("y")?;
			let argument = Angle::parameter([x, y].get(source).copied().or_fail()?)?;
			let caller = caller.finish()?;
			let mut wires = [caller.qubit(1)?, caller.qubit(0)?, caller.qubit(3)?];
			if reverse {
				wires.swap(0, 1);
			}
			let bound = bind(
				&caller,
				handle.clone(),
				&wires,
				&[Control::new(caller.qubit(2)?, Zero)],
				&[argument],
				&[(x, value), (y, value)],
			)?;
			Ok(digest([Checked::bound(&bound)])?.0)
		};
	let first = build(false, 0, 0.5, &handle)?;
	verify_eq!(first, build(false, 0, 0.5, &handle)?)?;
	verify_ne!(first, build(true, 0, 0.5, &handle)?)?;
	verify_ne!(first, build(false, 1, 0.5, &handle)?)?;
	verify_ne!(first, build(false, 0, 0.25, &handle)?)?;
	verify_ne!(first, build(false, 0, 0.5, &handle.adjoint())?)?;
	verify_ne!(first, build(false, 0, 0.5, &handle.repeat(0)?)?)
}

#[gtest]
fn agreement_tracks_storage_across_detached_roots_and_raw_matrices_in_either_order() -> Result<()> {
	use crate::{KrausChannel, MatrixPolicy, NumericalOperator, QuantumPayload, ssa::Captures};
	use num_complex::Complex64;
	let matrix =
		|im| NumericalOperator::from_fn(1, MatrixPolicy::default(), |_, _| Complex64::new(1., im));
	let compare = |raw_first: bool, share: bool, tolerance: f64, im| -> Result<_> {
		let raw = matrix(im)?;
		let captured = if share { raw.clone() } else { matrix(im)? };
		let channel = KrausChannel::new(vec![captured], tolerance, MatrixPolicy::default())?;
		let bank = Captures {
			quantum: std::sync::Arc::new([(7, QuantumPayload::Channel(channel))].into()),
			..Captures::default()
		};
		let owner = super::call(vec![])?
			.program()
			.clone()
			.verify_with_captures(bank, CompileLimits::default())?;
		let handle = selected(&owner)?.repeat(0)?;
		let mut roots = [Checked::routine(&handle), Checked::matrix(&raw)];
		if raw_first {
			roots.reverse();
		}
		Ok(digest(roots)?.0)
	};
	for raw_first in [true, false] {
		let shared = compare(raw_first, true, 0., 0.)?;
		verify_eq!(shared, compare(raw_first, true, 0., 0.)?)?;
		verify_ne!(shared, compare(raw_first, false, 0., 0.)?)?;
		verify_ne!(shared, compare(raw_first, true, 0.125, 0.)?)?;
		verify_ne!(shared, compare(raw_first, true, 0., -0.)?)?;
	}
	Ok(())
}

#[gtest]
fn agreement_keeps_finite_edges_and_ranges_independent_of_file_and_owner() -> Result<()> {
	use crate::quantum::{Gate, QuantumRegionBuilder, SourceSpan};
	let build = |file: &str, start, edge| -> Result<_> {
		let mut builder = QuantumRegionBuilder::new(2, 0)?;
		builder.set_source(Some(SourceSpan::new(file, start, 4)?));
		let a = builder.gate(Gate::H, &[builder.qubit(0)?], &[])?;
		let b = builder.gate(Gate::X, &[builder.qubit(1)?], &[])?;
		if edge {
			builder.depend(a, b)?;
		}
		let child = Routine::<Unitary>::from_region(&builder.finish()?, CompileLimits::default())?;
		let nested = child.select(&child, CompileLimits::default())?;
		Ok((
			digest([Checked::routine(&child)])?.0,
			digest([Checked::routine(&nested)])?.0,
		))
	};
	let first = build("source one", 1, true)?;
	verify_eq!(first, build("second", 1, true)?)?;
	for changed in [
		build("source one", 1, false)?,
		build("source one", 0, true)?,
	] {
		verify_ne!(first.0, changed.0)?;
		verify_ne!(first.1, changed.1)?;
	}
	Ok(())
}

#[gtest]
fn agreement_releases_scratch_and_spends_one_work_allowance_across_all_roots() -> Result<()> {
	use crate::semantic::ErrorKind;
	let definition = phase(Angle::pi(1, 4)?)?;
	let handle = selected(&definition)?;
	let original = CompileLimits::default();
	let measure = |limits| {
		let mut hash = Digest::default();
		let (len, left) = hash.checked(
			[Checked::routine(&handle), Checked::program(&definition)],
			limits,
		)?;
		Ok::<_, crate::semantic::SemanticError>((hash.finalize(), len, left))
	};
	let (expected, len, left) = measure(original)?;
	verify_eq!(left.storage_bytes, original.storage_bytes)?;
	let work = original.nodes.checked_sub(left.nodes).or_fail()?;
	let mut low = 0usize;
	let mut high = original.storage_bytes;
	while low < high {
		let mid = low.midpoint(high);
		if measure(CompileLimits {
			nodes: work,
			storage_bytes: mid,
			..original
		})
		.is_ok()
		{
			high = mid;
		} else {
			low = mid.checked_add(1).or_fail()?;
		}
	}
	let exact = CompileLimits {
		nodes: work,
		storage_bytes: high,
		..original
	};
	for short in [
		CompileLimits {
			nodes: work.checked_sub(1).or_fail()?,
			..exact
		},
		CompileLimits {
			storage_bytes: high.checked_sub(1).or_fail()?,
			..exact
		},
	] {
		verify_eq!(measure(short).err().or_fail()?.kind, ErrorKind::Resource)?;
		let (actual, retry_len, remaining) = measure(exact)?;
		verify_eq!((actual, retry_len), (expected, len))?;
		verify_eq!((remaining.nodes, remaining.storage_bytes), (0, high))?;
	}
	// A borrowed bounded writer can fail after taking a partial record.
	let mut bytes = [0u8; 41];
	let mut sink = bytes.as_mut_slice();
	verify_true!(
		super::Writer::agreement(&mut sink, original)?
			.program(&definition)
			.is_err()
	)?;
	verify_true!(sink.is_empty())?;
	verify_eq!(measure(original)?.0, expected)?;
	Ok(())
}

#[gtest]
fn agreement_distinguishes_rebinding_from_a_cloned_invocation() -> Result<()> {
	use crate::{
		quantum::{Control, QuantumRegionBuilder},
		routine::inspect::{bind, rebind},
	};
	let limits = CompileLimits::default();
	let mut child = QuantumRegionBuilder::new(1, 0)?;
	let theta = child.parameter("theta")?;
	child.global_phase(Angle::parameter(theta)?, &[])?;
	let handle = Routine::<Unitary>::from_region(&child.finish()?, limits)?;
	let caller = QuantumRegionBuilder::new(2, 0)?.finish()?;
	let source = Angle::pi(1, 4)?;
	let make = || {
		bind(
			&caller,
			handle.clone(),
			&[caller.qubit(0)?],
			&[Control::new(caller.qubit(1)?, Zero)],
			std::slice::from_ref(&source),
			&[],
		)
	};
	let call = make()?;
	let another = make()?;
	let rebound = rebind(&caller, call.symbolic(), &[])?;
	let pair = |right| digest([Checked::bound(&call), Checked::bound(right)]);
	let cloned = call.clone();
	let shared = pair(&cloned)?;
	verify_ne!(shared.0, pair(&rebound)?.0)?;
	verify_ne!(pair(&rebound)?.0, pair(&another)?.0)?;
	verify_eq!(
		digest([Checked::bound(&call)])?,
		digest([Checked::bound(&another)])?
	)
}

#[gtest]
fn agreement_preserves_independently_shared_capture_components() -> Result<()> {
	use crate::{
		MatrixPolicy, NumericalOperator, QuantumPayload, classical::ScalarValue, ssa::Captures,
	};
	use std::sync::Arc;
	let compare = |shared: u8| -> Result<_> {
		let scalar = || Arc::from([ScalarValue::boolean(true)]);
		let states = || Arc::from([true, false]);
		let matrix = NumericalOperator::from_fn(1, MatrixPolicy::default(), |_, _| {
			num_complex::Complex64::ONE
		})?;
		let quantum = |control_states| {
			Arc::new(
				[(
					5,
					QuantumPayload::Matrix {
						matrix: matrix.clone(),
						control_states,
					},
				)]
				.into(),
			)
		};
		let signs = states();
		let first = Captures {
			scalars: scalar(),
			quantum: quantum(Arc::clone(&signs)),
			..Captures::default()
		};
		let second = Captures {
			scalars: if shared & 1 != 0 {
				first.scalars.clone()
			} else {
				scalar()
			},
			exact: if shared & 2 != 0 {
				first.exact.clone()
			} else {
				Arc::default()
			},
			quantum: if shared & 4 != 0 {
				first.quantum.clone()
			} else {
				quantum(if shared & 8 != 0 { signs } else { states() })
			},
		};
		let publish = |bank| -> Result<_> {
			Ok(super::call(vec![])?
				.program()
				.clone()
				.verify_with_captures(bank, CompileLimits::default())?)
		};
		let left = publish(first)?;
		let right = publish(second)?;
		Ok(digest([Checked::program(&left), Checked::program(&right)])?.0)
	};
	// A shared quantum map necessarily shares its matrix control storage.
	let mut observed = std::collections::BTreeSet::new();
	for sharing in 0..12 {
		let hash = compare(sharing)?;
		verify_eq!(hash, compare(sharing)?)?;
		verify_true!(observed.insert(hash))?;
	}
	Ok(())
}

#[gtest]
fn agreement_distinguishes_the_dispatched_sign_of_exact_zero_independent_of_cache_hits()
-> Result<()> {
	let zero = Angle::pi(0, 1)?;
	let direct = phase(zero.negated()?)?;
	let before = digest([Checked::program(&direct)])?;
	super::check_runs(&direct, &[0.0_f64.to_bits()])?;
	verify_eq!(before, digest([Checked::program(&direct)])?)?;
	zero.evaluate(&std::collections::BTreeMap::new())?;
	let adjoint = phase(zero.negated()?)?;
	super::check_runs(&adjoint, &[(-0.0_f64).to_bits()])?;
	verify_ne!(before.0, digest([Checked::program(&adjoint)])?.0)
}

#[gtest]
fn agreement_observes_nested_phases_and_shared_select_arms_even_under_zero_power() -> Result<()> {
	use crate::quantum::{Gate, QuantumRegionBuilder};
	use proptest::test_runner::{Config, RngAlgorithm, TestCaseError, TestRng, TestRunner};
	fn check(numerator: i16, count: usize, negative: bool) -> Result<()> {
		let limits = CompileLimits::default();
		let leaf = |angle, change_basis: bool| -> Result<_> {
			let mut circuit = QuantumRegionBuilder::new(1, 0)?;
			let q = circuit.qubit(0)?;
			circuit.gate(Gate::H, &[q], &[])?;
			if change_basis {
				circuit.gate(Gate::X, &[q], &[])?;
			}
			circuit.global_phase(Angle::pi(angle, 128)?, &[])?;
			Ok(Routine::<Unitary>::from_region(&circuit.finish()?, limits)?)
		};
		let phase = i64::from(numerator);
		let compare = |angle, share, change_basis| -> Result<_> {
			let outside = leaf(0, false)?;
			let left = leaf(angle, change_basis)?.conjugated_by(&outside, limits)?;
			let right = if share {
				left.clone()
			} else {
				leaf(angle, change_basis)?.conjugated_by(&outside, limits)?
			};
			let selected = left
				.select(&right, limits)?
				.controlled(&[if negative { Zero } else { One }], limits)?
				.repeat(count)?;
			Ok(digest([Checked::routine(&selected)])?.0)
		};
		let baseline = compare(phase, true, false)?;
		verify_eq!(baseline, compare(phase, true, false)?)?;
		verify_ne!(
			baseline,
			compare(phase.checked_add(1).or_fail()?, true, false)?
		)?;
		verify_ne!(baseline, compare(phase, false, false)?)?;
		verify_ne!(baseline, compare(phase, true, true)?)
	}
	check(0, 0, true)?;
	let mut runner = TestRunner::new_with_rng(
		Config {
			cases: 32,
			failure_persistence: None,
			..Config::default()
		},
		TestRng::deterministic_rng(RngAlgorithm::ChaCha),
	);
	runner
		.run(
			&(-127_i16..128, 0usize..100, proptest::bool::ANY),
			|(angle, count, negative)| {
				check(angle, count, negative)
					.map_err(|error| TestCaseError::fail(error.to_string()))
			},
		)
		.map_err(|error| std::io::Error::other(error.to_string()))?;
	Ok(())
}

#[gtest]
fn agreement_preserves_the_order_and_boundaries_of_related_roots() -> Result<()> {
	let owner = phase(Angle::pi(1, 4)?)?;
	let handle = selected(&owner)?;
	let forward = digest([Checked::program(&owner), Checked::routine(&handle)])?;
	let reversed = digest([Checked::routine(&handle), Checked::program(&owner)])?;
	verify_ne!(forward.0, reversed.0)?;
	let mut split = Digest::default();
	let (_, remaining) = split.checked([Checked::program(&owner)], CompileLimits::default())?;
	let (_, remaining) = split.checked([Checked::routine(&handle)], remaining)?;
	verify_ne!(forward.0, split.finalize())?;
	verify_lt!(remaining.nodes, forward.2)
}
