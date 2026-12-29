//! Compare call profiles with independently written primitive requests.
mod columns;
use super::*;
use proptest::{
	prelude::{TestCaseError, any, prop_assert_eq},
	test_runner::{Config, RngAlgorithm, TestRng, TestRunner},
};

use quest_language::vm::{FiniteReplay, GateRequest, QuantumBackend};

#[derive(Default, Debug, PartialEq)]
struct Requests([Vec<(crate::GateAction, Vec<usize>)>; 16]);

impl QuantumBackend for Requests {
	type Error = crate::Error;
	fn apply_gate(&mut self, request: GateRequest<'_>) -> crate::Result<()> {
		for (sector, leaves) in self.0.iter_mut().enumerate() {
			if request
				.controls
				.iter()
				.all(|control| (sector & (1 << control.qubit) != 0) == control.positive)
			{
				leaves.push((request.action()?, request.targets.to_vec()));
			}
		}
		Ok(())
	}
	fn measure(&mut self, _: usize) -> crate::Result<bool> {
		Err(crate::Error::InvalidId)
	}
	fn reset(&mut self, _: usize) -> crate::Result<()> {
		Err(crate::Error::InvalidId)
	}
	fn barrier(&mut self, _: &[usize]) -> crate::Result<()> {
		Err(crate::Error::InvalidId)
	}
}

#[gtest]
fn nested_signs_and_direction_match_the_explicit_controlled_sequence() {
	let mut runner = TestRunner::new_with_rng(
		Config {
			cases: 64,
			failure_persistence: None,
			..Config::default()
		},
		TestRng::deterministic_rng(RngAlgorithm::ChaCha),
	);
	let cases = (
		any::<[bool; 2]>(),
		any::<bool>(),
		any::<bool>(),
		0usize..4,
		0usize..4,
	);
	let result = runner.run(&cases, |(outer, adjoint, density, inner, repeats)| {
		let limits = CompileLimits::default();
		let mut out = QuantumRegionBuilder::new(1, 0)?;
		out.gate(Gate::Sx, &[out.qubit(0)?], &[])?;
		let outside = Routine::<Unitary>::from_region(&out.finish()?, limits)?;
		let mut leaf = QuantumRegionBuilder::new(1, 0)?;
		leaf.gate(Gate::T, &[leaf.qubit(0)?], &[])?;
		leaf.global_phase(Angle::radians(0.125)?, &[])?;
		let middle = Routine::<Unitary>::from_region(&leaf.finish()?, limits)?;
		let signs = outer.map(|one| {
			if one {
				ControlState::One
			} else {
				ControlState::Zero
			}
		});
		let selected = middle
			.repeat(inner)?
			.conjugated_by(&outside, limits)?
			.select(&middle, limits)?
			.controlled(&signs, limits)?;
		// The checked view's two controls become ordinary positions in this
		// enclosing signature. This puts both callers on the same four wires.
		let empty =
			Routine::<Unitary>::from_region(&QuantumRegionBuilder::new(4, 0)?.finish()?, limits)?;
		let nested = selected.conjugated_by(&empty, limits)?;
		let mut flat = QuantumRegionBuilder::new(4, 0)?;
		let q = flat.qubit(0)?;
		let selector = flat.qubit(1)?;
		let [a, b] = signs;
		let mut controls = [
			Control::new(flat.qubit(2)?, a),
			Control::new(flat.qubit(3)?, b),
			Control::new(selector, ControlState::Zero),
		];
		flat.gate(Gate::Sx, &[q], &[])?;
		for _ in 0..inner {
			flat.gate(Gate::T, &[q], &controls)?;
			flat.global_phase(Angle::radians(0.125)?, &controls)?;
		}
		flat.gate(Gate::Sxdg, &[q], &[])?;
		let [_, _, arm] = &mut controls;
		*arm = Control::new(selector, ControlState::One);
		flat.gate(Gate::T, &[q], &controls)?;
		flat.global_phase(Angle::radians(0.125)?, &controls)?;
		let explicit = Routine::<Unitary>::from_region(&flat.finish()?, limits)?;
		let caller = QuantumRegionBuilder::new(4, 0)?;
		let wires = [
			caller.qubit(2)?,
			caller.qubit(0)?,
			caller.qubit(3)?,
			caller.qubit(1)?,
		];
		let region = caller.finish()?;
		let evaluate = |body: Routine<Unitary>| -> std::result::Result<_, TestCaseError> {
			let handle = if adjoint { body.adjoint() } else { body };
			let call = inspect::bind(&region, handle.repeat(repeats)?, &wires, &[], &[], &[])?;
			let costs = Inventory::from_operations(
				4,
				[&call].into_iter(),
				density,
				RecipeLimits::default(),
				None,
			)?;
			let trace = CommunicationCost::from_operations([&call].into_iter(), &ledger())?;
			let mut active = Requests::default();
			let replay = FiniteReplay::new(&call, 100_000)?;
			let bytes = replay.storage_bytes(1_000_000)?;
			replay.run(100_000, bytes, &mut active, None, |_| Ok(()))?;
			active.check_columns(outer, adjoint, inner, repeats)?;
			Ok((
				(
					costs.native_dispatches(),
					costs.logical_state_passes(),
					costs.arithmetic(),
					active,
				),
				trace,
			))
		};
		let (nested_requests, nested_trace) = evaluate(nested)?;
		let (explicit_requests, explicit_trace) = evaluate(explicit)?;
		prop_assert_eq!(nested_requests, explicit_requests);
		// The nested call has distinct framing. It also appends the
		// selector after inherited signs, while the builder sorts by wire.
		prop_assert_eq!(nested_trace == explicit_trace, repeats == 0);
		Ok(())
	});
	expect_true!(result.is_ok(), "{result:?}");
}

#[gtest]
fn matrix_profiles_reuse_only_the_permitted_forward_and_adjoint_pairs() -> Result<()> {
	let policy = MatrixPolicy::default();
	let limits = CompileLimits::default();
	let caller = QuantumRegionBuilder::new(2, 0)?;
	let wires = [caller.qubit(1)?, caller.qubit(0)?];
	let region = caller.finish()?;
	let matrix = BoundGate::X.matrix(policy)?;
	let native = matrix.clone().admit_unitary(1e-12, policy, 64)?;
	let diagonal = BoundGate::Z.matrix(policy)?;
	let mut traces = Vec::new();
	for (operator, variants, payload, applies) in [
		(matrix, 4, 1024, 8),
		(native, 2, 128, 4),
		(diagonal, 4, 256, 8),
	] {
		let mut builder = QuantumRegionBuilder::new(1, 0)?;
		builder.numerical(operator, &[builder.qubit(0)?], &[])?;
		let body = Routine::<Numerical>::from_region(&builder.finish()?, 0., policy, limits)?;
		let pair = body.select(&body, limits)?;
		let direct = inspect::bind(&region, pair.clone(), &wires, &[], &[], &[])?;
		let reverse = inspect::bind(&region, pair.adjoint(), &wires, &[], &[], &[])?;
		let active = [&direct, &reverse];
		let inventory =
			|limits| Inventory::from_operations(2, active.into_iter(), true, limits, None);
		let costs = inventory(RecipeLimits::default())?;
		expect_eq!(costs.unique_matrices(), 2);
		expect_eq!(costs.native_variants(), variants);
		expect_eq!(costs.payload_bytes(), payload);
		expect_eq!(costs.native_apply_calls(), applies);
		let exact = RecipeLimits::new(costs.work(), 3, costs.retained_bytes().saturating_add(2))?;
		expect_eq!(inventory(exact)?, costs);
		expect_true!(
			inventory(RecipeLimits::new(
				costs.work().saturating_sub(1),
				3,
				exact.storage_bytes()
			)?)
			.is_err()
		);
		expect_true!(
			inventory(RecipeLimits::new(costs.work(), 2, exact.storage_bytes())?).is_err()
		);
		expect_true!(
			inventory(RecipeLimits::new(
				costs.work(),
				3,
				exact.storage_bytes().saturating_sub(1)
			)?)
			.is_err()
		);
		let inactive = inspect::bind(&region, pair.repeat(0)?, &wires, &[], &[], &[])?;
		let zero = Inventory::from_operations(
			2,
			[&inactive].into_iter(),
			true,
			RecipeLimits::new(1, 0, 0)?,
			None,
		)?;
		expect_eq!(zero.native_variants(), 0);
		traces.push(CommunicationCost::from_operations(
			active.into_iter(),
			&ledger(),
		)?);
	}
	let [embedded, native, _] = traces.as_slice() else {
		return Err(crate::Error::InvalidId.into());
	};
	expect_ne!(embedded, native);
	Ok(())
}

#[gtest]
fn repeated_shared_paths_reject_overflow_before_expansion() -> Result<()> {
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	builder.gate(Gate::H, &[builder.qubit(0)?], &[])?;
	let limits = CompileLimits::default();
	let leaf = Routine::<Unitary>::from_region(&builder.finish()?, limits)?;
	let caller = QuantumRegionBuilder::new(1, 0)?;
	let wires = [caller.qubit(0)?];
	let region = caller.finish()?;
	let graph = leaf.conjugated_by(&leaf, limits)?.repeat(usize::MAX)?;
	let call = inspect::bind(&region, graph, &wires, &[], &[], &[])?;
	let budget = ledger();
	expect_true!(
		Inventory::from_operations(
			1,
			[&call].into_iter(),
			false,
			RecipeLimits::default(),
			Some(&budget)
		)
		.is_err()
	);
	expect_eq!(budget.usage().retained_bytes, 0);
	expect_gt!(budget.usage().work, 0);
	expect_true!(CommunicationCost::from_operations([&call].into_iter(), &budget).is_err());
	expect_eq!(budget.usage().retained_bytes, 0);
	Ok(())
}
