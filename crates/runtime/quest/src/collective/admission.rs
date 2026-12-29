//! Native distributed communication-buffer requirements, checked before native entry.
use crate::{Error, Result};
use quest_compile::{
	Control, ControlState, GateAction, Operation, OracleFragment, RegionPlan,
	dispatch_recipe::{DispatchStep, GateRecipe, NativeDispatch, PrimitiveGate},
};

/// The semantic payload already binds all values, evidence and signed controls.
///
/// Bind the admitted physical pair mapping too. First uses give native allocation
/// order, independently of addresses and the ordering of the lookup trees.
#[cfg(any(feature = "qsvt", all(feature = "mpi", quest_native_mpi)))]
pub fn agree_matrix_pairs<S: ?Sized>(
	step: &mut super::Step<'_, S>,
	plan: &crate::execution::AdmittedPlan<'_>,
) {
	step.require_equal_with(|sink| {
		let ids = plan.matrix_pair_ids();
		sink.write_word(ids.len());
		for id in ids {
			sink.write_word(id);
		}
	});
}

/// Communication requirements of one physical operation. A dense matrix with
/// explicit native control evidence acts only on the target subspace. Otherwise
/// its controls are embedded as additional targets.
#[derive(Clone, Copy)]
pub struct Partition {
	local: usize,
}

impl Partition {
	/// A job has already established its actual rank placement and validated
	/// the local amplitude count against the register width.
	#[cfg(all(feature = "mpi", quest_native_mpi))]
	pub(crate) fn observed(deployment: quest_compile::DeploymentSnapshot) -> Result<Self> {
		Ok(Self {
			local: usize::try_from(deployment.local_amplitudes()).map_err(|_| Error::Overflow)?,
		})
	}

	pub(crate) fn new(width: usize, ranks: usize) -> Result<Self> {
		let local = 1usize
			.checked_shl(u32::try_from(width).map_err(|_| Error::Overflow)?)
			.and_then(|n| n.checked_div(ranks))
			.ok_or(Error::Overflow)?;
		Ok(Self { local })
	}

	pub(crate) fn matrix(
		self,
		matrix: &quest_compile::NumericalOperator,
		controls: usize,
	) -> Result<()> {
		if matrix.is_diagonal() {
			return Ok(());
		}
		let targets = if quest_compile::dispatch_recipe::MatrixRecipe::new(matrix, &[])?
			.uses_native_controls()
		{
			matrix.num_qubits()
		} else {
			matrix
				.num_qubits()
				.checked_add(controls)
				.ok_or(Error::Overflow)?
		};
		crate::native_admission::admit_dense_partition(self.local, targets.max(1))
	}

	pub(crate) fn gate(self, action: GateAction, zeros: usize) -> Result<usize> {
		let recipe = GateRecipe::lower(action, zeros)?;
		for call in recipe.dispatches() {
			match call {
				NativeDispatch::ToggleZero(_)
				| NativeDispatch::Apply(DispatchStep::Native(
					PrimitiveGate::H
					| PrimitiveGate::X
					| PrimitiveGate::Y
					| PrimitiveGate::Rx(_)
					| PrimitiveGate::Ry(_),
				)) => crate::native_admission::admit_dense_partition(self.local, 1)?,
				NativeDispatch::Apply(
					DispatchStep::Native(
						PrimitiveGate::Z | PrimitiveGate::Rz(_) | PrimitiveGate::Swap,
					)
					| DispatchStep::PhaseGate(_)
					| DispatchStep::ScalarPhase(_),
				) => {}
			}
		}
		Ok(recipe.native_calls())
	}

	/// One state-vector visit. Angles and direction affect values only.
	#[cfg(any(feature = "qsvt", all(feature = "mpi", quest_native_mpi)))]
	#[cfg_attr(
		not(test),
		expect(
			dead_code,
			reason = "used by closed calls at the coordinated runtime switch"
		)
	)]
	pub(crate) fn profile(
		self,
		op: quest_compile::language::vm::direct::prepared::ProfileOperation<'_>,
	) -> Result<usize> {
		use quest_compile::{
			BoundGate,
			language::{GateKind, vm::direct::prepared::ProfileOperation},
		};
		match op {
			ProfileOperation::Gate(kind, signs) => {
				let zeros = signs.values().filter(|&one| !one).count();
				let shape = if kind == GateKind::GlobalPhase {
					GateAction::GlobalPhase(0.)
				} else {
					let angles = [0.; 3]
						.get(..kind.definition().parameter_count)
						.ok_or(Error::Value("gate arity"))?;
					GateAction::Gate(BoundGate::from_kind(kind, angles)?)
				};
				self.gate(shape, zeros)
			}
			ProfileOperation::Matrix(matrix, signs) => {
				self.matrix(matrix, signs.count())?;
				Ok(1)
			}
		}
	}
}
pub fn admit(plan: &RegionPlan, ranks: usize, limit: usize) -> Result<()> {
	let mut admission = Admission {
		partition: Partition::new(plan.num_qubits(), ranks)?,
		limit,
		seen: Vec::new(),
	};
	for instruction in plan.instructions() {
		admission.operation(instruction.operation(), 0, false, 0)?;
	}
	Ok(())
}
struct Admission<'a> {
	partition: Partition,
	limit: usize,
	seen: Vec<(&'a OracleFragment, usize, bool)>,
}
impl<'a> Admission<'a> {
	fn gate(&self, action: GateAction, controls: &[Control], negative: bool) -> Result<()> {
		let negative = negative || controls.iter().any(|c| c.state() == ControlState::Zero);
		// The legacy walker only needs the capacity check.
		self.partition.gate(action, usize::from(negative))?;
		Ok(())
	}
	fn operation(
		&mut self,
		operation: &'a Operation,
		inherited: usize,
		negative: bool,
		depth: usize,
	) -> Result<()> {
		match operation {
			Operation::Gate { gate, controls, .. } => {
				self.gate(GateAction::Gate(gate.clone()), controls, negative)?;
			}
			Operation::GlobalPhase { controls, radians } => {
				self.gate(GateAction::GlobalPhase(*radians), controls, negative)?;
			}
			Operation::Numerical {
				matrix, controls, ..
			} => {
				self.partition.matrix(
					matrix,
					controls
						.len()
						.checked_add(inherited)
						.ok_or(Error::Overflow)?,
				)?;
			}
			Operation::Oracle {
				fragment, controls, ..
			} => {
				let inherited = inherited
					.checked_add(controls.len())
					.ok_or(Error::Overflow)?;
				let negative = negative || controls.iter().any(|c| c.state() == ControlState::Zero);
				self.oracle(fragment, inherited, negative, depth)?;
			}
			Operation::Barrier { .. } => {}
			_ => return Err(Error::Unsupported("collective irreversible operation")),
		}
		Ok(())
	}
	fn oracle(
		&mut self,
		fragment: &'a OracleFragment,
		inherited: usize,
		negative: bool,
		depth: usize,
	) -> Result<()> {
		if depth >= 64 {
			return Err(Error::Unsupported("collective oracle nesting"));
		}
		if let Some((_, previous, _)) = self
			.seen
			.iter_mut()
			.find(|(body, _, sign)| body.shares_storage_with(fragment) && *sign == negative)
		{
			if *previous >= inherited {
				return Ok(());
			}
			*previous = inherited;
		} else {
			let required = self
				.seen
				.len()
				.checked_add(1)
				.and_then(|n| n.checked_mul(size_of::<(&OracleFragment, usize, bool)>()))
				.ok_or(Error::Overflow)?;
			if required > self.limit {
				return Err(Error::Budget {
					requested: required,
					available: self.limit,
				});
			}
			self.seen
				.try_reserve_exact(1)
				.map_err(|_| Error::Allocation)?;
			self.seen.push((fragment, inherited, negative));
		}
		for operation in fragment.operations() {
			self.operation(operation, inherited, negative, depth.saturating_add(1))?;
		}
		Ok(())
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use quest_compile::{Gate, QuantumRegionBuilder};
	#[test]
	fn one_amplitude_per_rank_accepts_diagonal_but_rejects_dense_primitives() {
		for (gate, accepted) in [
			(Gate::Z, true),
			(Gate::H, false),
			(Gate::X, false),
			(Gate::Y, false),
		] {
			let mut builder = QuantumRegionBuilder::new(1, 0).unwrap();
			builder
				.gate(gate, &[builder.qubit(0).unwrap()], &[])
				.unwrap();
			let plan = builder.finish().unwrap().bind(&[]).unwrap().plan().unwrap();
			assert_eq!(admit(&plan, 2, 4096).is_ok(), accepted);
		}
	}
	#[test]
	fn controlled_oracle_dense_embedding_and_cache_profiles_are_admitted() {
		use quest_compile::{Control, MatrixPolicy, NumericalOperator};
		let values = faer::Mat::from_fn(2, 2, |row, col| {
			crate::Complex64::new(f64::from(row != col), 0.)
		});
		let mut body = QuantumRegionBuilder::new(1, 0).unwrap();
		body.numerical(
			NumericalOperator::from_view(&values, MatrixPolicy::default()).unwrap(),
			&[body.qubit(0).unwrap()],
			&[],
		)
		.unwrap();
		let fragment = OracleFragment::builder(body.finish().unwrap().bind(&[]).unwrap())
			.matrix_tolerance(1e-12)
			.unwrap()
			.build()
			.unwrap();
		for (width, accepted) in [(2, false), (3, true)] {
			let mut outer = QuantumRegionBuilder::new(width, 0).unwrap();
			outer
				.oracle(&fragment, &[outer.qubit(0).unwrap()], &[])
				.unwrap();
			outer
				.oracle(
					&fragment,
					&[outer.qubit(0).unwrap()],
					&[Control::new(outer.qubit(1).unwrap(), ControlState::One)],
				)
				.unwrap();
			let plan = outer.finish().unwrap().bind(&[]).unwrap().plan().unwrap();
			assert_eq!(admit(&plan, 2, 4096).is_ok(), accepted);
			assert!(matches!(admit(&plan, 2, 0), Err(Error::Budget { .. })));
		}
	}
	#[test]
	fn negative_phase_controls_admit_the_native_x_wrappers() {
		use quest_compile::Control;
		for (state, accepted) in [(ControlState::One, true), (ControlState::Zero, false)] {
			let mut builder = QuantumRegionBuilder::new(2, 0).unwrap();
			builder
				.gate(
					Gate::S,
					&[builder.qubit(0).unwrap()],
					&[Control::new(builder.qubit(1).unwrap(), state)],
				)
				.unwrap();
			let plan = builder.finish().unwrap().bind(&[]).unwrap().plan().unwrap();
			assert_eq!(admit(&plan, 4, 4096).is_ok(), accepted);
		}
	}
}

#[cfg(test)]
mod unitary_controls_tests {
	use super::*;
	#[cfg(any(feature = "qsvt", all(feature = "mpi", quest_native_mpi)))]
	#[googletest::gtest]
	fn admitted_pair_order_uses_first_request_and_rejects_insufficient_storage_before_commit()
	-> googletest::Result<()> {
		use googletest::prelude::*;
		use quest_compile::{MatrixPolicy, NumericalOperator, QuantumRegionBuilder};
		let environment = crate::Environment::builder().build()?;
		let resources = &environment.resources;
		let build =
			|share: bool| -> crate::Result<RegionPlan> {
				let source =
					faer::Mat::from_fn(2, 2, |r, c| crate::Complex64::new(f64::from(r != c), 0.));
				let unitary =
					|| {
						NumericalOperator::from_view(&source, MatrixPolicy::default())?
							.admit_unitary(1e-12, MatrixPolicy::default(), 64)
					};
				let first = unitary()?;
				let last = if share { first.clone() } else { unitary()? };
				let mut builder = QuantumRegionBuilder::new(3, 0)?;
				let target = builder.qubit(0)?;
				let control = builder.qubit(2)?;
				builder.numerical(first.clone(), &[target], &[])?;
				builder.numerical(unitary()?, &[target], &[])?;
				builder.numerical(
					last,
					&[target],
					&[Control::new(control, ControlState::Zero)],
				)?;
				builder.numerical(first, &[target], &[])?;
				Ok(builder.finish()?.bind(&[])?.plan()?)
			};
		for shared in [true, false, true] {
			let before = resources.allocated_bytes();
			let plan = build(shared)?;
			admit(&plan, 4, 4096)?;
			let mut inputs = resources.preparation_inputs()?;
			let admission = resources.admit_plan(plan.clone(), &inputs, None)?;
			let expected = if shared { [0, 1, 0] } else { [0, 1, 2] };
			expect_eq!(admission.matrix_pair_ids().collect::<Vec<_>>(), expected);
			let reserved = resources.allocated_bytes().saturating_sub(before);
			drop(admission);
			inputs.available = reserved.saturating_sub(1);
			expect_true!(matches!(
				resources.admit_plan(plan, &inputs, None),
				Err(Error::Budget { .. })
			));
			expect_eq!(resources.allocated_bytes(), before);
		}
		Ok(())
	}

	#[cfg(any(feature = "qsvt", all(feature = "mpi", quest_native_mpi)))]
	#[googletest::gtest]
	fn releasing_matrix_uploads_makes_room_for_a_second_owner() -> googletest::Result<()> {
		use googletest::prelude::*;
		use quest_compile::{MatrixPolicy, NumericalOperator, QuantumRegionBuilder};
		const UPLOAD: usize =
			size_of::<crate::execution::MatrixUpload>() + size_of::<[[crate::Complex64; 4]; 2]>();
		let env = crate::Environment::builder().build()?;
		let resources = &env.resources;
		let mut builder = QuantumRegionBuilder::new(1, 0)?;
		let swap = NumericalOperator::from_fn(2, MatrixPolicy::default(), |r, c| {
			crate::Complex64::new(f64::from(r != c), 0.)
		})?;
		builder.numerical(swap, &[builder.qubit(0)?], &[])?;
		let plan = builder.finish()?.bind(&[])?.plan()?;
		let mut inputs = resources.preparation_inputs()?;
		let first = resources.admit_plan(plan.clone(), &inputs, None)?;
		let held = first.preparation_report().retained_bytes;
		// Lookup trees and request tuples are gone before commit. Both
		// row-major transfers must still be charged until materialization.
		expect_eq!(resources.allocated_bytes().checked_sub(held), Some(UPLOAD));

		// Leave precisely one more walk's peak once the first upload drops.
		inputs.available = held;
		let Err(Error::Budget {
			requested: peak, ..
		}) = resources.admit_plan(plan.clone(), &inputs, None)
		else {
			return fail!("expected the matrix request to exceed its retained charge");
		};
		expect_gt!(peak, resources.allocated_bytes());
		let spare = resources
			.memory_budget()
			.bytes()
			.checked_sub(held)
			.and_then(|n| n.checked_sub(peak))
			.or_fail()?;
		let guard = resources.reserve(spare)?;
		expect_true!(matches!(
			resources.admit_plan(plan.clone(), &resources.preparation_inputs()?, None),
			Err(Error::Budget { .. })
		));
		let first = first.materialize()?;
		expect_eq!(resources.preparation_inputs()?.available, peak);
		let second = resources
			.admit_plan(plan, &resources.preparation_inputs()?, None)?
			.materialize()?;
		drop(guard);
		expect_eq!(resources.allocated_bytes().checked_sub(held), Some(held));
		drop(first);
		expect_eq!(resources.allocated_bytes(), held);
		drop(second);
		expect_eq!(resources.allocated_bytes(), 0);
		Ok(())
	}

	#[cfg(any(feature = "qsvt", all(feature = "mpi", quest_native_mpi)))]
	#[googletest::gtest]
	fn a_library_hit_still_needs_lookup_storage_before_commit() -> googletest::Result<()> {
		use googletest::prelude::*;
		use quest_compile::{Gate, QuantumRegionBuilder, dispatch_recipe::GateRecipeLibrary};
		let environment = crate::Environment::builder().build()?;
		let resources = &environment.resources;
		let mut builder = QuantumRegionBuilder::new(2, 0)?;
		for wire in [0, 1, 0] {
			builder.gate(Gate::H, &[builder.qubit(wire)?], &[])?;
		}
		let plan = builder.finish()?.bind(&[])?.plan()?;
		admit(&plan, 2, 4096)?;
		let mut library = GateRecipeLibrary::default();
		let mut inputs = resources.preparation_inputs()?;
		let first = resources.admit_plan(plan.clone(), &inputs, Some(&mut library))?;
		let held = resources.allocated_bytes();
		let report = first.preparation_report();
		expect_eq!(report.static_gates, 3);
		expect_eq!(report.shared_decompositions, 1);
		expect_eq!(report.retained_bytes, held);
		let library_bytes = library.retained_bytes();
		// Even the warm walk must fit the temporary lookup alongside the
		// retained slots. A rejected walk leaves the first admission intact.
		inputs.available = held;
		expect_true!(matches!(
			resources.admit_plan(plan.clone(), &inputs, Some(&mut library)),
			Err(Error::Budget { .. })
		));
		expect_eq!(resources.allocated_bytes(), held);
		expect_eq!(library.retained_bytes(), library_bytes);
		let second =
			resources.admit_plan(plan, &resources.preparation_inputs()?, Some(&mut library))?;
		expect_eq!(second.preparation_report(), report);
		drop(first);
		expect_eq!(resources.allocated_bytes(), held);
		drop(second);
		expect_eq!(resources.allocated_bytes(), 0);
		Ok(())
	}

	#[test]
	fn dense_unitary_uses_target_count_and_general_keeps_embedding_bound() {
		let values = faer::Mat::from_fn(2, 2, |r, c| crate::Complex64::new(f64::from(r != c), 0.));
		let general = quest_compile::NumericalOperator::from_view(
			&values,
			quest_compile::MatrixPolicy::default(),
		)
		.unwrap();
		let unitary = general
			.clone()
			.admit_unitary(1e-12, quest_compile::MatrixPolicy::default(), 64)
			.unwrap();
		for (matrix, accepted) in [(general, false), (unitary, true)] {
			let mut builder = quest_compile::QuantumRegionBuilder::new(4, 0).unwrap();
			let controls = [0, 1, 3]
				.into_iter()
				.map(|q| quest_compile::Control::new(builder.qubit(q).unwrap(), ControlState::One))
				.collect::<Vec<_>>();
			builder
				.numerical(matrix, &[builder.qubit(2).unwrap()], &controls)
				.unwrap();
			let plan = builder.finish().unwrap().bind(&[]).unwrap().plan().unwrap();
			for ranks in [2, 4] {
				assert_eq!(admit(&plan, ranks, 4096).is_ok(), accepted);
			}
		}
	}
}
