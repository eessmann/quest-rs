//! Check finite invocations before and after independently verified linking.
use super::call::Invocation;
use crate::routine::Callee;
use crate::{
	Angle, Routine, Unitary,
	quantum::{
		Control,
		ControlState::{One, Zero},
		Error, Gate, QuantumRegionBuilder, RetainedStorage,
	},
	semantic::CompileLimits,
};
use googletest::prelude::*;

fn invoke(
	caller: &crate::quantum::QuantumRegion,
	child: Callee,
	wires: &[crate::quantum::QubitId],
	controls: &[Control],
	angles: &[Angle],
	storage: &mut RetainedStorage,
	limits: CompileLimits,
) -> crate::quantum::Result<(Invocation, CompileLimits)> {
	let (definition, limits) =
		super::call::Definition::new(child, storage, caller.limits().max_matrix_bytes, limits)?;
	definition.invoke(caller.provenance(), wires, controls, angles, limits)
}

fn rotation() -> Result<Routine<Unitary>> {
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	let theta = Angle::parameter(builder.parameter("theta")?)?;
	builder.global_phase(theta.clone(), &[])?;
	builder.gate(Gate::Rz(theta.negated()?), &[builder.qubit(0)?], &[])?;
	Ok(Routine::<Unitary>::from_region(
		&builder.finish()?,
		CompileLimits::default(),
	)?)
}

#[gtest]
fn caller_checks_foreign_leaves_and_all_wires_before_aliases_even_at_zero() -> Result<()> {
	let limits = CompileLimits::default();
	let view = rotation()?.controlled(&[Zero], limits)?.repeat(0)?;
	let mut builder = QuantumRegionBuilder::new(3, 0)?;
	let theta = Angle::parameter(builder.parameter("outer")?)?;
	let caller = builder.finish()?;
	let mut other = QuantumRegionBuilder::new(3, 0)?;
	let foreign = Angle::parameter(other.parameter("other")?)?;
	let cancelled = foreign.added(&foreign.negated()?)?;
	let a = caller.qubit(0)?;
	let b = caller.qubit(1)?;
	let c = caller.qubit(2)?;
	let mut storage = RetainedStorage::default();
	let mut check = |wires: &[_], controls: &[_], angles: &[_]| {
		invoke(
			&caller,
			Callee::Unitary(view.clone()),
			wires,
			controls,
			angles,
			&mut storage,
			limits,
		)
	};
	let args = &[theta];
	expect_true!(matches!(
		check(&[a, a], &[Control::new(other.qubit(0)?, One)], args),
		Err(Error::InvalidId)
	));
	expect_true!(matches!(
		check(&[a, b], &[Control::new(b, One)], args),
		Err(Error::DuplicateOperand)
	));
	expect_true!(matches!(
		check(&[a, a], &[], args),
		Err(Error::DuplicateOperand)
	));
	expect_true!(matches!(check(&[a], &[], args), Err(Error::Arity { .. })));
	expect_true!(matches!(check(&[a, b], &[], &[]), Err(Error::Binding)));
	expect_true!(matches!(
		check(&[a, b], &[], &[cancelled]),
		Err(Error::InvalidId)
	));
	let (call, _) = check(&[c, b], &[Control::new(a, One)], args)?;
	expect_eq!(call.targets(), &[c]);
	expect_eq!(
		call.controls(),
		&[Control::new(a, One), Control::new(b, Zero)]
	);
	Ok(())
}

// Use the retained builder records until the public finite call switch.
// Keep each occurrence with its actual provenance so it can be reloaded.
#[cfg(feature = "templates")]
pub fn sequence<const N: usize>(gates: [Routine<Unitary>; N]) -> Result<Routine<Unitary>> {
	use crate::quantum::{ProgramLimits, program::Records};
	let limits = ProgramLimits::default();
	let mut caller = Records::with_limits(1, 0, limits)?;
	for (index, gate) in gates.into_iter().enumerate() {
		let id = caller.define(index.to_string(), gate)?;
		caller.call(id, &[caller.qubit(0)?], &[], &[])?;
	}
	let schedule = caller.scheduled()?;
	let (history, limits) = super::FiniteHistory::reserve(
		schedule.len(),
		0,
		&caller.provenance().clone().into(),
		limits.compile,
	)?;
	let mut import = super::Import::new(1, 0, schedule.len(), 0, history, 0, limits)?;
	let formals = std::collections::BTreeMap::new();
	for site in schedule {
		import.site(site.id, site.provenance, site.source.as_ref())?;
		import.call(&site.operation, &formals)?;
	}
	Ok(import.finish()?)
}

fn link<K: crate::routine::Coherent>(
	caller: &crate::quantum::QuantumRegion,
	calls: &[Invocation],
	limits: CompileLimits,
) -> Result<Routine<K>> {
	let (history, limits) = super::FiniteHistory::reserve(0, 0, caller.provenance_arc(), limits)?;
	let mut import = super::Import::new(
		caller.num_qubits(),
		caller.parameters().len(),
		calls.len(),
		0,
		history,
		0,
		limits,
	)?;
	let formals = import.formals(caller)?;
	for call in calls {
		import.call(call, &formals)?;
	}
	Ok(import.finish()?)
}

#[gtest]
fn one_child_in_both_directions_keeps_each_actual_and_full_controlled_phase() -> Result<()> {
	use crate::routine::compose_tests::phase;
	let limits = CompileLimits::default();
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	let angle = Angle::parameter(builder.parameter("turn")?)?;
	builder.global_phase(angle, &[])?;
	let leaf = Routine::<Unitary>::from_region(&builder.finish()?, limits)?;
	let mut builder = QuantumRegionBuilder::new(4, 0)?;
	let angle = Angle::parameter(builder.parameter("a")?)?;
	let other = Angle::parameter(builder.parameter("b")?)?;
	let caller = builder.finish()?;
	let local = [caller.qubit(2)?, caller.qubit(1)?];
	let controls = [
		Control::new(caller.qubit(3)?, Zero),
		Control::new(caller.qubit(0)?, One),
	];
	let make = |count| -> Result<_> {
		let mut storage = RetainedStorage::default();
		let forward = leaf.controlled(&[One], limits)?.repeat(count)?;
		let reverse = leaf.controlled(&[Zero], limits)?.inverse().repeat(count)?;
		let (first, rest) = invoke(
			&caller,
			Callee::Unitary(forward),
			&local,
			&controls,
			std::slice::from_ref(&other),
			&mut storage,
			limits,
		)?;
		let (second, rest) = invoke(
			&caller,
			Callee::Unitary(reverse),
			&local,
			&controls,
			std::slice::from_ref(&angle),
			&mut storage,
			rest,
		)?;
		let linked = link::<Unitary>(
			&caller,
			&[first, second],
			CompileLimits {
				blocks: 2,
				..limits
			},
		)?;
		Ok((linked.entry.owner, rest))
	};
	let (once, cost) = make(1)?;
	let (many, many_cost) = make(1_000_000)?;
	expect_eq!(cost, many_cost);
	expect_eq!(once.retained_bytes(), many.retained_bytes());
	let fresh = once
		.program()
		.clone()
		.verify_with_captures(once.captures().clone(), limits)?;
	expect_ne!(once.snapshot(), fresh.snapshot());
	for (snapshot, repeat) in [(&once, 1.0), (&fresh, 1.0), (&many, 1_000_000.0)] {
		let table = snapshot.program();
		for basis in 0..16 {
			let bits = std::array::from_fn::<_, 4, _>(|i| basis & (1 << i) != 0);
			let expected = match bits {
				[true, true, _, false] => 0.25,
				[true, false, _, false] => -0.125,
				_ => 0.0,
			};
			expect_eq!(
				phase(table, table.entry, &bits, &[0.125, 0.25])?,
				repeat * expected
			);
		}
	}
	Ok(())
}

#[gtest]
fn rebind_one_call_after_a_foreign_binding_preserves_each_signed_zero_and_exact_target()
-> Result<()> {
	use crate::{
		BoundAngleTarget,
		ssa::{RoutineAngle, RoutineBody},
	};
	let limits = CompileLimits::default();
	let mut child = QuantumRegionBuilder::new(1, 0)?;
	for name in ["a", "b", "c"] {
		let formal = child.parameter(name)?;
		child.global_phase(Angle::parameter(formal)?, &[])?;
	}
	let child = Routine::<Unitary>::from_region(&child.finish()?, limits)?;
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	let theta = builder.parameter("theta")?;
	let caller = builder.finish()?;
	let args = [
		Angle::parameter(theta)?.negated()?,
		Angle::pi(1, 4)?,
		Angle::radians(-0.0)?,
	];
	let (call, _) = invoke(
		&caller,
		Callee::Unitary(child),
		&[caller.qubit(0)?],
		&[],
		&args,
		&mut RetainedStorage::default(),
		limits,
	)?;
	let bind = |value| -> Result<_> {
		let bound = caller.clone().bind(&[(theta, value)])?;
		let resolved = call.bind(&mut caller.bindings(&[(theta, value)])?)?;
		// Both the signed formal and the opaque actual can evaluate to
		// dyadic negative zero. They retain different binding obligations.
		verify_eq!(resolved.symbolic().angles(), args.as_slice())?;
		verify_eq!(call.identity(), resolved.symbolic().identity())?;
		let (history, limits) =
			super::FiniteHistory::reserve(0, 0, bound.provenance_arc(), limits)?;
		let mut import = super::Import::new(1, 0, 1, 0, history, 0, limits)?;
		import.bound_call(&resolved)?;
		Ok(import.finish::<Unitary>()?.entry.owner)
	};
	let negative = bind(0.0)?;
	let foreign = QuantumRegionBuilder::new(1, 0)?.finish()?;
	expect_true!(matches!(
		call.bind(&mut foreign.bindings(&[])?),
		Err(Error::InvalidId)
	));
	let positive = bind(-0.0)?;
	expect_ne!(negative.snapshot(), positive.snapshot());
	for (owner, expected) in [(negative, -0.0f64), (positive, 0.0f64)] {
		let table = owner.program();
		let RoutineBody::Coherent(body) = &table.routine(table.entry).or_fail()?.body else {
			return fail!("expected a coherent invocation");
		};
		let args = &body
			.instructions
			.iter()
			.flat_map(|op| op.operation.bindings())
			.next()
			.or_fail()?
			.angles;
		let [
			RoutineAngle::Bound {
				radians: a,
				target: t,
			},
			RoutineAngle::Bound {
				radians: b,
				target: pi,
			},
			RoutineAngle::Bound { radians: c, .. },
		] = args.as_slice()
		else {
			return fail!("all three arguments must stay bound");
		};
		expect_eq!(a.to_bits(), expected.to_bits());
		expect_eq!(
			t.as_ref(),
			Some(&BoundAngleTarget::DyadicRadians {
				bits: expected.to_bits()
			})
		);
		expect_eq!(b.to_bits(), std::f64::consts::FRAC_PI_4.to_bits());
		expect_eq!(
			pi.as_ref(),
			Some(&BoundAngleTarget::RationalPi {
				numerator: 1.into(),
				denominator: 4.into()
			})
		);
		expect_eq!(c.to_bits(), (-0.0f64).to_bits());
	}
	Ok(())
}

#[gtest]
fn shared_history_survives_relinking_and_only_the_first_use_pays_for_sources() -> Result<()> {
	use crate::{Numerical, quantum::SourceSpan};
	let limits = CompileLimits::default();
	let mut builder = QuantumRegionBuilder::new(2, 0)?;
	let first = builder.gate(Gate::X, &[builder.qubit(0)?], &[])?;
	let source = SourceSpan::new("x".repeat(8192), 1, 3)?;
	builder.set_source(Some(source.clone()));
	let second = builder.gate(Gate::H, &[builder.qubit(1)?], &[])?;
	builder.depend(second, first)?;
	let leaf = Routine::<Unitary>::from_region(&builder.finish()?, limits)?;
	let caller = QuantumRegionBuilder::new(2, 0)?.finish()?;
	let wires = &[caller.qubit(1)?, caller.qubit(0)?];
	let make = |callee, storage: &mut RetainedStorage| {
		invoke(&caller, callee, wires, &[], &[], storage, limits)
	};
	let mut storage = RetainedStorage::default();
	let (call, start) = make(Callee::Unitary(leaf.clone()), &mut storage)?;
	let (weak, later) = make(Callee::Numerical(leaf.clone().into()), &mut storage)?;
	let view = crate::routine::inspect::invocation(&weak);
	verify_eq!(view.identity(), call.identity())?;
	verify_eq!(view.kind(), crate::ssa::RoutineKind::Numerical)?;
	verify_eq!(call.kind(), crate::ssa::RoutineKind::Unitary)?;
	verify_eq!(view.call_frames(), 1)?;
	expect_gt!(
		later
			.storage_bytes
			.checked_sub(start.storage_bytes)
			.or_fail()?,
		leaf.entry
			.owner
			.retained_bytes()
			.checked_add(8192)
			.or_fail()?
	);
	expect_true!(link::<Unitary>(&caller, std::slice::from_ref(&weak), limits).is_err());
	let parent = link::<Numerical>(&caller, &[call.clone(), weak], limits)?;
	let root = crate::routine::inspect::routine(&parent);
	let child = root
		.body()
		.instructions
		.iter()
		.flat_map(|gate| gate.operation.bindings())
		.next()
		.or_fail()?
		.routine;
	let order = root
		.child(child)
		.or_fail()?
		.body()
		.instructions
		.iter()
		.filter_map(|site| match &site.operation {
			crate::ssa::CoherentOperation::Gate { gate, .. } => Some(*gate),
			_ => None,
		})
		.collect::<Vec<_>>();
	verify_eq!(order, vec![crate::GateKind::H, crate::GateKind::X])?;
	verify_true!(root.child(call.identity().1).is_none())?;
	let mut fresh = RetainedStorage::default();
	let (nested, cost) = make(Callee::Numerical(parent.clone()), &mut fresh)?;
	expect_gt!(
		limits
			.storage_bytes
			.checked_sub(cost.storage_bytes)
			.or_fail()?,
		parent
			.entry
			.owner
			.retained_bytes()
			.checked_add(8192)
			.or_fail()?
	);
	let (_, shared) = make(Callee::Unitary(leaf), &mut fresh)?;
	expect_ge!(
		shared.storage_bytes,
		start.storage_bytes.checked_add(8192).or_fail()?
	);
	// Caller + parent + weakened forwarder + leaf. Both paths must share the leaf.
	let root = link::<Numerical>(
		&caller,
		&[nested, call],
		CompileLimits {
			blocks: 4,
			..limits
		},
	)?;
	let history = root
		.entry
		.lineage
		.as_ref()
		.or_fail()?
		.histories()
		.find(|history| history.source(second).is_some())
		.or_fail()?;
	expect_eq!(history.source(second), Some(&source));
	expect_eq!(history.explicit_edges(), &[(second, first)]);
	Ok(())
}

#[gtest]
fn independent_definitions_stay_distinct_after_a_failed_link_and_retry() -> Result<()> {
	let limits = CompileLimits::default();
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	builder.gate(Gate::X, &[builder.qubit(0)?], &[])?;
	let region = builder.finish()?;
	// The direct path fits a small budget without reserving the linker's indices.
	let make = || {
		Routine::<Unitary>::from_region(
			&region,
			CompileLimits {
				storage_bytes: 16 * 1024,
				..limits
			},
		)
	};
	let first = make()?;
	let second = make()?;
	expect_false!(first.same_entry(&second));
	let outer = QuantumRegionBuilder::new(1, 0)?.finish()?;
	let mut storage = RetainedStorage::default();
	let mut invoke = |child| {
		invoke(
			&outer,
			Callee::Unitary(child),
			&[outer.qubit(0)?],
			&[],
			&[],
			&mut storage,
			limits,
		)
	};
	let (first, _) = invoke(first)?;
	let (second, _) = invoke(second)?;
	let two = CompileLimits {
		blocks: 2,
		..limits
	};
	let shared = link::<Unitary>(&outer, &[first.clone(), first.clone()], two)?;
	let distinct = [first, second];
	expect_true!(link::<Unitary>(&outer, &distinct, two).is_err());
	let success = link::<Unitary>(
		&outer,
		&distinct,
		CompileLimits {
			blocks: 3,
			..limits
		},
	)?;
	expect_false!(shared.same_entry(&success));
	Ok(())
}

#[gtest]
fn a_zero_power_keeps_the_matrix_without_requesting_a_backend_handler() -> Result<()> {
	use crate::{MatrixPolicy, Numerical, NumericalOperator, quantum::ProgramLimits};
	use num_complex::Complex64;
	let limits = CompileLimits::default();
	let policy = MatrixPolicy::default();
	let raw = NumericalOperator::from_fn(2, policy, |i, j| Complex64::from(f64::from(i != j)))?;
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	builder.numerical(raw.clone(), &[builder.qubit(0)?], &[])?;
	let child = Routine::<Numerical>::from_region(&builder.finish()?, 0.0, policy, limits)?;
	let caller = QuantumRegionBuilder::with_limits(
		3,
		0,
		ProgramLimits {
			max_matrix_bytes: raw.bytes(),
			..Default::default()
		},
	)?
	.finish()?;
	let mut storage = RetainedStorage::default();
	storage.matrix(&raw)?;
	let controls = [
		Control::new(caller.qubit(2)?, Zero),
		Control::new(caller.qubit(0)?, One),
	];
	let mut make = |repeat| -> Result<_> {
		let (call, _) = invoke(
			&caller,
			Callee::Numerical(child.adjoint().repeat(repeat)?),
			&[caller.qubit(1)?],
			&controls,
			&[],
			&mut storage,
			limits,
		)?;
		expect_eq!(call.controls(), &controls);
		let view = crate::routine::inspect::invocation(&call);
		let key = view
			.body()
			.instructions
			.iter()
			.find_map(|site| match &site.operation {
				crate::ssa::CoherentOperation::Matrix { capture, .. } => Some(*capture),
				_ => None,
			})
			.or_fail()?;
		verify_eq!(view.matrix(key).or_fail()?.storage(), raw.storage())?;
		Ok(link::<Numerical>(&caller, &[call], limits)?.entry.owner)
	};
	let inactive = make(0)?;
	let active = make(1)?;
	expect_false!(inactive.requirements().matrix());
	expect_true!(active.requirements().matrix());
	expect_eq!(storage.matrix_bytes(), raw.bytes());
	let (_, retained, _) = active.reachable_matrices().next().or_fail()?;
	expect_eq!(retained.storage(), raw.storage());
	expect_true!(retained.unitary_evidence().is_none());
	expect_true!(inactive.captures().quantum.values().any(|payload|
        matches!(payload, crate::QuantumPayload::Matrix{matrix,..} if matrix.storage()==raw.storage())));
	Ok(())
}

#[gtest]
fn opaque_actual_cannot_enter_a_compound_angle_through_a_forwarding_call() -> Result<()> {
	let limits = CompileLimits::default();
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	let formal = Angle::parameter(builder.parameter("theta")?)?;
	builder.global_phase(formal.added(&formal.negated()?)?, &[])?;
	let child = Routine::<Unitary>::from_region(&builder.finish()?, limits)?;
	let nested = child.select(&rotation()?, limits)?.repeat(0)?;
	let caller = QuantumRegionBuilder::new(2, 0)?.finish()?;
	let mut storage = RetainedStorage::default();
	let wires = [caller.qubit(0)?, caller.qubit(1)?];
	let mut invoke = |angle| {
		invoke(
			&caller,
			Callee::Unitary(nested.clone()),
			&wires,
			&[],
			&[angle],
			&mut storage,
			limits,
		)
	};
	expect_true!(matches!(
		invoke(Angle::radians(0.0)?),
		Err(Error::Unsupported("opaque compound angle substitution"))
	));
	invoke(Angle::pi(1, 3)?)?;
	Ok(())
}
