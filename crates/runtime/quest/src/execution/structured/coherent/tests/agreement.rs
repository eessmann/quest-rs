use super::Standalone;
use super::{Environment, InterpreterLimits, QubitCount, invoke, prepare_dispatch};
use crate::{
	DeploymentSnapshot,
	execution::coherent::{Limits, Placement, Prepared},
	preparation::GateRecipeLibrary,
};
use googletest::prelude::*;
use quest_compile::{
	__macro_support::Invocation,
	language::{diagnostic::ResourceKind, semantic::CompileLimits},
};

// Most tests exercise only the reservation. The commit test carries an
// owned, preallocated slot all the way through publication.
impl AsRef<Self> for crate::environment::Reservation<'_> {
	fn as_ref(&self) -> &Self {
		self
	}
}

fn exhausted(error: &crate::Error, kind: ResourceKind) -> bool {
	let crate::Error::Language(error) = error else {
		return false;
	};
	let quest_compile::LanguageError::Semantic(error) = &**error else {
		return false;
	};
	error
		.resource
		.as_ref()
		.is_some_and(|usage| usage.resource == kind)
}

fn minimum(mut high: usize, accept: impl Fn(usize) -> Result<bool>) -> Result<usize> {
	let mut low = 0usize;
	while low < high {
		let mid = low.midpoint(high);
		if accept(mid)? {
			high = mid;
		} else {
			low = mid.checked_add(1).or_fail()?;
		}
	}
	Ok(high)
}

fn limits() -> Limits {
	Limits {
		work: CompileLimits::default().nodes,
		output_bytes: 1 << 20,
	}
}

fn compare(
	env: &Environment,
	source: Invocation,
	snapshot: DeploymentSnapshot,
	library: Option<&mut GateRecipeLibrary>,
	limits: Limits,
) -> Result<[u8; 32]> {
	let dispatch = prepare_dispatch(
		source.verified().runnable().or_fail()?,
		InterpreterLimits::default(),
	)?;
	let slot = env.resources.reserve(size_of::<Prepared>())?;
	let placement = Placement {
		deployment: snapshot,
		rank: 0,
		ranks: 1,
		slot: &slot,
	};
	let admitted = env
		.resources
		.admit_coherent(source, &dispatch, placement, library, limits)?;
	Ok(*admitted.digest())
}

#[gtest]
fn one_rank_compares_inactive_bindings_independently_of_local_cache_history() -> Result<()> {
	let env = Environment::builder().build()?;
	let state = env.state_vector(QubitCount::new(2)?)?;
	let snapshot = state.deployment().compiler_snapshot()?;
	let before = env.allocated_bytes();
	let build = |angle: f64| {
		invoke! {
			gate child(theta) a { rz(theta) a; }
			gate outer(theta) a { child(theta) a; }
			qubit[2] q;
			h q[1];
			pow(0) @ negctrl @ outer(${angle}) q[1],q[0];
		}
	};
	let mut library = GateRecipeLibrary::default();
	let cold = compare(&env, build(0.125)?, snapshot, Some(&mut library), limits())?;
	verify_eq!(library.len(), 1)?;
	let warm = compare(&env, build(0.125)?, snapshot, Some(&mut library), limits())?;
	let private = compare(&env, build(0.125)?, snapshot, None, limits())?;
	verify_eq!(cold, warm)?;
	verify_eq!(cold, private)?;
	let changed = compare(&env, build(0.25)?, snapshot, None, limits())?;
	verify_ne!(cold, changed)?;
	verify_eq!(env.allocated_bytes(), before)
}

#[gtest]
fn group_and_native_modes_are_checked_locally_before_using_the_library() -> Result<()> {
	let env = Environment::builder().build()?;
	let state = env.state_vector(QubitCount::new(2)?)?;
	let local = state.deployment().compiler_snapshot()?;
	let before = env.allocated_bytes();
	let source = invoke! {qubit[2] q; h q[1];}?;
	let dispatch = prepare_dispatch(
		source.verified().runnable().or_fail()?,
		InterpreterLimits::default(),
	)?;
	let mut library = GateRecipeLibrary::default();
	let mismatch =
		|gpu, threads| DeploymentSnapshot::new(local.kind(), 2, gpu, false, threads, 0, 1, 4);
	let slot = env.resources.reserve(size_of::<Prepared>())?;
	for (deployment, (rank, ranks)) in [
		(local, (1, 2)),
		(local, (0, 2)),
		(mismatch(!local.gpu(), local.multithreaded())?, (0, 1)),
		(mismatch(local.gpu(), !local.multithreaded())?, (0, 1)),
		(super::deployment(2, 0, 2)?, (0, 2)),
	] {
		let result = env.resources.admit_coherent(
			source.clone(),
			&dispatch,
			Placement {
				deployment,
				rank,
				ranks,
				slot: &slot,
			},
			Some(&mut library),
			limits(),
		);
		verify_true!(matches!(
			result,
			Err(crate::Error::DeploymentMismatch { .. })
		))?;
		verify_eq!(library.len(), 0)?;
		verify_eq!(
			env.allocated_bytes().checked_sub(before),
			Some(size_of::<Prepared>())
		)?;
	}
	let admitted = env.resources.admit_coherent(
		source,
		&dispatch,
		Placement {
			deployment: local,
			rank: 0,
			ranks: 1,
			slot,
		},
		Some(&mut library),
		limits(),
	)?;
	verify_eq!(library.len(), 1)?;
	drop(admitted.materialize()?);
	verify_eq!(env.allocated_bytes(), before)
}

#[gtest]
fn common_deployment_and_policy_ignore_rank_and_local_capacity() -> Result<()> {
	use crate::{MemoryBudget, environment::RuntimeResources};
	let env = Environment::builder().build()?;
	let source = invoke! {qubit[3] q; h q[0];}?;
	let dispatch = prepare_dispatch(
		source.verified().runnable().or_fail()?,
		InterpreterLimits::default(),
	)?;
	let native = quest_sys::get_quest_env()?;
	// Synthetic placements exercise the local decision only. No collective
	// or native allocation uses this fixture.
	let compare = |rank, ranks, bytes| -> Result<_> {
		let resources = RuntimeResources::new_collective(
			quest_sys::QuestEnvironment {
				is_distributed: true,
				rank: i32::try_from(rank)?,
				num_nodes: i32::try_from(ranks)?,
				..native
			},
			MemoryBudget::new(bytes),
		);
		let snapshot = super::deployment(3, rank, ranks)?;
		let slot = resources.reserve(size_of::<Prepared>())?;
		let admitted = resources.admit_coherent(
			source.clone(),
			&dispatch,
			Placement {
				deployment: snapshot,
				rank,
				ranks,
				slot: &slot,
			},
			None,
			limits(),
		)?;
		Ok(*admitted.digest())
	};
	let baseline = compare(0, 2, 1 << 20)?;
	verify_eq!(baseline, compare(1, 2, 2 << 20)?)?;
	verify_ne!(baseline, compare(0, 1, 1 << 20)?)?;
	verify_ne!(baseline, compare(0, 4, 1 << 20)?)?;
	let epsilon = quest_sys::get_qu_est_validation_epsilon()?;
	quest_sys::set_qu_est_validation_epsilon(epsilon.next_up())?;
	let changed = compare(0, 2, 1 << 20);
	quest_sys::set_qu_est_validation_epsilon(epsilon)?;
	verify_ne!(baseline, changed?)?;
	verify_eq!(baseline, compare(0, 2, 1 << 20)?)?;
	verify_eq!(env.allocated_bytes(), 0)
}

#[gtest]
fn refused_frozen_output_releases_uploads_and_preserves_the_existing_plan() -> Result<()> {
	use crate::execution::profiles::tests::{complex_flip, matrix_routine};
	let env = Environment::builder().build()?;
	let mut state = env.state_vector(QubitCount::new(1)?)?;
	state.init_zero()?;
	let before = env.allocated_bytes();
	let snapshot = state.deployment().compiler_snapshot()?;
	let flip = matrix_routine(complex_flip()?)?;
	let source = invoke! {
		routine pulse[1] = ${flip};
		qubit q;
		pulse q;
		output int[64] a = 6 * 7;
	}?;
	let dispatch = prepare_dispatch(
		source.verified().runnable().or_fail()?,
		InterpreterLimits::default(),
	)?;
	let first_slot = env.resources.reserve(size_of::<Prepared>())?;
	let retry_slot = env.resources.reserve(size_of::<Prepared>())?;
	let prepare = |slot, output_bytes| {
		env.resources.admit_coherent(
			source.clone(),
			&dispatch,
			Placement {
				deployment: snapshot,
				rank: 0,
				ranks: 1,
				slot,
			},
			None,
			Limits {
				output_bytes,
				..limits()
			},
		)
	};
	// Six header words, one length and name byte, then type, width and value.
	let first = prepare(&first_slot, 81)?;
	let expected = *first.digest();
	let (mut prepared, _) = first.materialize()?;
	let live = env.allocated_bytes();
	verify_true!(matches!(
		prepare(&retry_slot, 80),
		Err(crate::Error::Budget {
			requested: 81,
			available: 80
		})
	))?;
	verify_eq!(env.allocated_bytes(), live)?;
	verify_eq!(state.amplitude(0)?, crate::Complex64::ONE)?;
	let retry = prepare(&retry_slot, 81)?;
	verify_eq!(retry.digest(), &expected)?;
	drop(retry);
	let output = prepared.admit_run(&mut state)?.execute()?;
	verify_eq!(state.amplitude(1)?, crate::Complex64::ONE)?;
	verify_eq!(output.outputs["a"].as_scalar().or_fail()?.to_i128()?, 42)?;
	drop((prepared, first_slot, retry_slot));
	verify_eq!(env.allocated_bytes(), before)
}

#[gtest]
fn active_matrix_profiles_cost_work_once_across_a_million_fixed_repeats() -> Result<()> {
	use crate::execution::profiles::tests::{complex_flip, matrix_routine};

	let env = Environment::builder().build()?;
	let state = env.state_vector(QubitCount::new(3)?)?;
	let snapshot = state.deployment().compiler_snapshot()?;
	let slot = env.resources.reserve(size_of::<Prepared>())?;
	let before = env.allocated_bytes();
	let base = matrix_routine(complex_flip()?)?.adjoint();
	let measure = |count| -> Result<_> {
		let step = base.repeat(count)?;
		let source = invoke! {
			routine step[1] = ${step};
			qubit[3] q;
			negctrl @ ctrl @ step q[0],q[1],q[2];
			ctrl @ negctrl @ step q[0],q[1],q[2];
		}?;
		let dispatch = prepare_dispatch(
			source.verified().runnable().or_fail()?,
			InterpreterLimits::default(),
		)?;
		let attempt = |work| -> Result<_> {
			let value = match env.resources.admit_coherent(
				source.clone(),
				&dispatch,
				Placement {
					deployment: snapshot,
					rank: 0,
					ranks: 1,
					slot: &slot,
				},
				None,
				Limits {
					work,
					output_bytes: 48,
				},
			) {
				Ok(plan) => Some(*plan.digest()),
				Err(error) if exhausted(&error, ResourceKind::CompileNodes) => None,
				Err(e) => return Err(e.into()),
			};
			verify_eq!(env.allocated_bytes(), before)?;
			Ok(value)
		};
		let high = minimum(limits().work, |work| Ok(attempt(work)?.is_some()))?;
		let digest = attempt(high)?.or_fail()?;
		verify_eq!(attempt(high.checked_sub(1).or_fail()?)?, None)?;
		verify_eq!(attempt(high)?, Some(digest))?;
		Ok((high, digest))
	};
	let zero = measure(0)?;
	let once = measure(1)?;
	verify_gt!(once.0, zero.0)?;
	verify_ne!(once.1, zero.1)?;
	for count in [65, 1_000_000] {
		let repeated = measure(count)?;
		verify_eq!(repeated.0, once.0)?;
		verify_ne!(repeated.1, once.1)?;
	}
	Ok(())
}

#[gtest]
fn a_prepaid_plan_slot_covers_only_its_inline_owners() -> Result<()> {
	use crate::execution::profiles::tests::{complex_flip, matrix_routine};
	let env = Environment::builder().build()?;
	let resources = &env.resources;
	let state = env.state_vector(QubitCount::new(2)?)?;
	let deployment = state.deployment().compiler_snapshot()?;
	let before = env.allocated_bytes();
	let flip = matrix_routine(complex_flip()?)?;
	let source = invoke! {routine flip[1] = ${flip}; qubit[2] q; ctrl @ flip q[0], q[1];}?;
	let dispatch = prepare_dispatch(
		source.verified().runnable().or_fail()?,
		InterpreterLimits::default(),
	)?;
	let standalone = resources.close_coherent(
		source.clone(),
		&dispatch,
		&resources.preparation_inputs()?,
		Standalone(deployment),
		None,
		|_| Ok(()),
	)?;
	let held = env.allocated_bytes().checked_sub(before).or_fail()?;
	let retained = standalone.preparation_report().retained_bytes;
	drop(standalone);
	let attempt = |slot| {
		resources.admit_coherent(
			source.clone(),
			&dispatch,
			Placement {
				deployment,
				rank: 0,
				ranks: 1,
				slot,
			},
			None,
			limits(),
		)
	};
	let short = resources.reserve(size_of::<Prepared>().checked_sub(1).or_fail()?)?;
	verify_true!(matches!(attempt(short), Err(crate::Error::Value(_))))?;
	let slot = resources.reserve(size_of::<Prepared>())?;
	let after_slot = env.allocated_bytes();
	let admitted = attempt(slot)?;
	let extra = env.allocated_bytes().checked_sub(after_slot).or_fail()?;
	verify_eq!(extra.checked_add(Prepared::INLINE_CHARGED), Some(held))?;
	let (owner, slot) = admitted.materialize()?;
	verify_eq!(
		owner
			.preparation_report()
			.retained_bytes
			.checked_add(Prepared::INLINE_CHARGED),
		Some(retained)
	)?;
	verify_eq!(
		env.allocated_bytes().checked_sub(after_slot),
		Some(owner.preparation_report().retained_bytes)
	)?;
	drop((owner, slot));
	verify_eq!(env.allocated_bytes(), before)
}

#[gtest]
fn live_slot_register_uploads_and_temporary_indices_share_one_capacity() -> Result<()> {
	use crate::{
		Error, MemoryBudget,
		execution::profiles::tests::{complex_flip, matrix_routine},
	};
	use quest_compile::{
		MatrixPolicy, Numerical, QuantumRegionBuilder, Routine, language::vm::RuntimeCause,
	};
	let env = Environment::builder()
		.memory_budget(MemoryBudget::new(4 << 20))
		.build()?;
	let resources = &env.resources;
	let state = env.state_vector(QubitCount::new(5)?)?;
	let slot = resources.reserve(size_of::<Prepared>())?;
	let before = env.allocated_bytes();
	let available = resources.preparation_inputs()?.available;
	let deployment = state.deployment().compiler_snapshot()?;
	let mut region = QuantumRegionBuilder::new(1, 0)?;
	for _ in 0..32 {
		region.numerical(complex_flip()?, &[region.qubit(0)?], &[])?;
	}
	let spare = Routine::<Numerical>::from_region(
		&region.finish()?,
		0.,
		MatrixPolicy::default(),
		CompileLimits::default(),
	)?;
	let flip = matrix_routine(complex_flip()?)?;
	let inactive = invoke! {routine spare[1] = ${spare.clone()}; qubit[5] q;}?;
	let theta = quest_compile::Angle::pi(1, 128)?;
	let active = invoke! {
		routine spare[1] = ${spare};
		routine pulse[1] = ${flip};
		qubit[5] q;
		ctrl(4) @ pulse q[0],q[1],q[2],q[3],q[4];
		rz(${theta}) q[1];
	}?;
	for (source, dormant) in [(inactive, true), (active, false)] {
		let dispatch = prepare_dispatch(
			source.verified().runnable().or_fail()?,
			InterpreterLimits::default(),
		)?;
		let attempt = |bytes| -> crate::Result<_> {
			let _other = resources.reserve(available.checked_sub(bytes).ok_or(Error::Overflow)?)?;
			let live = env.allocated_bytes();
			let admitted = resources.admit_coherent(
				source.clone(),
				&dispatch,
				Placement {
					deployment,
					rank: 0,
					ranks: 1,
					slot: &slot,
				},
				None,
				limits(),
			)?;
			Ok((
				*admitted.digest(),
				env.allocated_bytes()
					.checked_sub(live)
					.ok_or(Error::Overflow)?,
			))
		};
		let high = minimum(available, |bytes| {
			let accepted = match attempt(bytes) {
				Ok(_) => true,
				Err(Error::Budget { .. } | Error::Circuit(quest_compile::Error::StorageLimit)) => {
					false
				}
				Err(Error::StructuredExecution(e))
					if matches!(e.cause, RuntimeCause::StorageLimit) =>
				{
					false
				}
				Err(error) if exhausted(&error, ResourceKind::StorageBytes) => false,
				Err(error) => return Err(error.into()),
			};
			verify_eq!(env.allocated_bytes(), before)?;
			Ok(accepted)
		})?;
		let accepted = attempt(high)?;
		let short = attempt(high.checked_sub(1).or_fail()?).err().or_fail()?;
		verify_gt!(high, accepted.1)?;
		if dormant {
			verify_true!(matches!(
				short,
				Error::Circuit(quest_compile::Error::StorageLimit)
			))?;
			// The source walker has its own bounded public measurement.
			// It may use all remaining capacity except the dispatch heap.
			let heap = dispatch
				.retained_bytes()
				.checked_sub(size_of_val(&dispatch))
				.or_fail()?;
			let available = high.checked_sub(heap).or_fail()?;
			let source_fits = |storage_bytes| {
				source.original().retained_bytes_with(
					&mut quest_compile::language::quantum::RetainedStorage::for_publication(),
					CompileLimits {
						storage_bytes,
						..CompileLimits::default()
					},
				)
			};
			source_fits(available)?;
			verify_true!(source_fits(available.checked_sub(1).or_fail()?).is_err())?;
		} else {
			verify_true!(exhausted(&short, ResourceKind::StorageBytes))?;
			let scratch = high.checked_sub(accepted.1).or_fail()?;
			verify_digest_scratch(&source, &dispatch, scratch)?;
		}
		verify_eq!(env.allocated_bytes(), before)?;
		verify_eq!(attempt(high)?, accepted)?;
		verify_eq!(env.allocated_bytes(), before)?;
	}
	Ok(())
}

fn verify_digest_scratch(
	source: &Invocation,
	dispatch: &quest_compile::language::vm::direct::prepared::PreparedDispatch,
	scratch: usize,
) -> Result<()> {
	use quest_compile::language::routine::inspect::{Checked, Digest};
	// Check the exact remaining scratch against the checked stream's
	// own budget with this program's one reachable physical operand.
	let mut matrices = dispatch.matrices();
	verify_eq!(matrices.len(), 1)?;
	let (_, matrix, _) = matrices.next().or_fail()?;
	let attempt = |storage_bytes| {
		Digest::default().checked(
			[
				Checked::original(source.original()),
				Checked::program(source.verified()),
				Checked::matrix(matrix),
			],
			CompileLimits {
				storage_bytes,
				..CompileLimits::default()
			},
		)
	};
	attempt(scratch)?;
	verify_true!(attempt(scratch.checked_sub(1).or_fail()?).is_err())
}

#[gtest]
fn optional_entry_specialization_is_local() -> Result<()> {
	use quest_compile::language::vm::RuntimeCause;
	let env = Environment::builder().build()?;
	let state = env.state_vector(QubitCount::new(2)?)?;
	let deployment = state.deployment().compiler_snapshot()?;
	let slot = env.resources.reserve(size_of::<Prepared>())?;
	for (source, lanes) in [
		(invoke! {qubit[2] q; negctrl @ rz(0.25) q[1],q[0];}?, 1),
		(
			invoke! {
				gate leaf(t) a { gphase(t); rz(t) a; }
				qubit[2] q;
				pow(0) @ negctrl @ rz(-0.0) q[0],q[1];
				pow(65) @ inv @ ry(-0.0) q;
				ctrl @ leaf(0.25) q[1],q[0];
			}?,
			2,
		),
	] {
		let entry = source.verified().runnable().or_fail()?;
		let open = |storage_bytes| {
			prepare_dispatch(
				entry,
				InterpreterLimits {
					storage_bytes,
					..InterpreterLimits::default()
				},
			)
		};
		let allowance = InterpreterLimits::default().storage_bytes;
		let specialized = open(allowance)?;
		let high = minimum(allowance, |bytes| match open(bytes) {
			Ok(_) => Ok(true),
			Err(e) if matches!(e.cause, RuntimeCause::StorageLimit) => Ok(false),
			Err(e) => Err(e.into()),
		})?;
		let mandatory = open(high)?;
		verify_eq!(mandatory.fixed_gates().count(), 0)?;
		verify_eq!(specialized.fixed_gates().count(), lanes)?;
		let digest = |dispatch| -> crate::Result<_> {
			Ok(*env
				.resources
				.admit_coherent(
					source.clone(),
					dispatch,
					Placement {
						deployment,
						rank: 0,
						ranks: 1,
						slot: &slot,
					},
					None,
					limits(),
				)?
				.digest())
		};
		verify_eq!(digest(&mandatory)?, digest(&specialized)?)?;
	}
	Ok(())
}

#[gtest]
fn a_shared_diamond_preserves_phase_and_ordered_controls() -> Result<()> {
	use proptest::test_runner::{Config, RngAlgorithm, TestCaseError, TestRng, TestRunner};
	let env = Environment::builder().build()?;
	let state = env.state_vector(QubitCount::new(3)?)?;
	let snapshot = state.deployment().compiler_snapshot()?;
	let before = env.allocated_bytes();
	let check = |phase: f64, reverse: bool| -> Result<_> {
		let build = |angle, swapped| {
			if swapped {
				invoke! {
					gate leaf(t) a { gphase(t); h a; }
					gate left(t) a { leaf(t) a; }
					gate right(t) a { leaf(t) a; }
					gate root(t) a { left(t) a; right(0.5) a; }
					qubit[3] q; negctrl @ ctrl @ root(${angle}) q[2],q[1],q[0];
				}
			} else {
				invoke! {
					gate leaf(t) a { gphase(t); h a; }
					gate left(t) a { leaf(t) a; }
					gate right(t) a { leaf(t) a; }
					gate root(t) a { left(t) a; right(0.5) a; }
					qubit[3] q; ctrl @ negctrl @ root(${angle}) q[2],q[1],q[0];
				}
			}
		};
		let digest = |angle, signs| compare(&env, build(angle, signs)?, snapshot, None, limits());
		let baseline = digest(phase, reverse)?;
		verify_eq!(baseline, digest(phase, reverse)?)?;
		verify_ne!(baseline, digest(phase.next_up(), reverse)?)?;
		verify_ne!(baseline, digest(phase, !reverse)?)?;
		verify_eq!(env.allocated_bytes(), before)
	};
	let mut runner = TestRunner::new_with_rng(
		Config {
			cases: 16,
			failure_persistence: None,
			..Config::default()
		},
		TestRng::deterministic_rng(RngAlgorithm::ChaCha),
	);
	runner.run(&(0.01f64..1., proptest::bool::ANY), |(phase, reverse)| {
		check(phase, reverse).map_err(|e| TestCaseError::fail(e.to_string()))
	})?;
	Ok(())
}

#[gtest]
fn one_rank_transfers_a_reserved_slot_through_commit_once() -> Result<()> {
	use crate::{
		collective::{ExecutionContext, Operation},
		environment::Reservation,
	};
	struct Slot<'env> {
		storage: Reservation<'env>,
		owner: Box<std::mem::MaybeUninit<Prepared<'env>>>,
	}
	impl<'env> AsRef<Reservation<'env>> for Slot<'env> {
		fn as_ref(&self) -> &Reservation<'env> {
			&self.storage
		}
	}
	let env = Environment::builder().build()?;
	let mut state = env.state_vector(QubitCount::new(1)?)?;
	state.init_zero()?;
	let before = env.allocated_bytes();
	let source = invoke! {qubit q; x q;}?;
	let dispatch = prepare_dispatch(
		source.verified().runnable().or_fail()?,
		InterpreterLimits::default(),
	)?;
	let mut commits = 0usize;
	let mut prepare = |work| {
		env.step(Operation::Prepare, &[], |step| {
			let slot = Slot {
				storage: env.resources.reserve(size_of::<Prepared>())?,
				owner: Box::new_uninit(),
			};
			let placement = Placement {
				deployment: state.deployment().compiler_snapshot()?,
				rank: step.rank(),
				ranks: step.ranks(),
				slot,
			};
			let admitted = env.resources.admit_coherent(
				source.clone(),
				&dispatch,
				placement,
				None,
				Limits { work, ..limits() },
			)?;
			step.require_equal(admitted.digest());
			step.commit(admitted, |admission, _| {
				commits = commits.saturating_add(1);
				let (owner, slot) = admission.materialize()?;
				crate::Result::Ok((Box::write(slot.owner, owner), slot.storage))
			})
		})
	};
	verify_true!(matches!(prepare(0), Err(crate::Error::Language(_))))?;
	verify_eq!(state.amplitude(0)?, crate::Complex64::ONE)?;
	verify_eq!(env.allocated_bytes(), before)?;
	let (mut owner, slot) = prepare(limits().work)?;
	verify_eq!(commits, 1)?;
	verify_eq!(state.amplitude(0)?, crate::Complex64::ONE)?;
	owner.admit_run(&mut state)?.execute()?;
	verify_eq!(state.amplitude(1)?, crate::Complex64::ONE)?;
	drop((owner, slot));
	verify_eq!(env.allocated_bytes(), before)
}

#[gtest]
fn a_dormant_matrix_still_shares_the_active_operands_identity_scope() -> Result<()> {
	use crate::{
		Complex64,
		execution::profiles::tests::{complex_flip, matrix_routine},
	};
	use quest_compile::{MatrixPolicy, NumericalOperator};
	let env = Environment::builder().build()?;
	let state = env.state_vector(QubitCount::new(1)?)?;
	let snapshot = state.deployment().compiler_snapshot()?;
	let before = env.allocated_bytes();
	let digest = |active, spare| -> Result<_> {
		let first = matrix_routine(active)?;
		let other = matrix_routine(spare)?;
		let source = invoke! {
			routine first[1]=${first};
			routine unused[1]=${other};
			qubit q; first q;
		}?;
		compare(&env, source, snapshot, None, limits())
	};
	let shared = || -> Result<_> {
		let matrix = complex_flip()?;
		digest(matrix.clone(), matrix)
	};
	let baseline = shared()?;
	verify_eq!(baseline, shared()?)?;
	let distinct = digest(complex_flip()?, complex_flip()?)?;
	verify_ne!(baseline, distinct)?;
	let modified = NumericalOperator::from_fn(2, MatrixPolicy::default(), |row, col| {
		if row == col {
			Complex64::ZERO
		} else {
			Complex64::ONE
		}
	})?;
	verify_ne!(distinct, digest(complex_flip()?, modified)?)?;
	verify_eq!(env.allocated_bytes(), before)
}

#[gtest]
fn one_evaluated_bit_changes_agreement_with_identical_checked_inputs() -> Result<()> {
	use super::super::agreement::Common;
	use quest_compile::language::{
		classical::{FloatWidth, ScalarValue},
		vm::direct::prepared::AdmissionEvent,
	};

	let env = Environment::builder().build()?;
	let state = env.state_vector(QubitCount::new(1)?)?;
	let deployment = state.deployment().compiler_snapshot()?;
	let inputs = env.resources.preparation_inputs()?;
	let source = invoke! {
		gate leaf(t) a { rz(tan(t)) a; }
		gate outer(t) a { leaf(t) a; }
		def unused(float[64] t, qubit a) { x a; }
		qubit q;
		float x = 0.25;
		unused(tan(x),q);
		outer(x) q;
		output int value = 42;
	}?;
	let dispatch = prepare_dispatch(
		source.verified().runnable().or_fail()?,
		InterpreterLimits::default(),
	)?;
	// Model a different host math result at the observer boundary only.
	// Both walks retain the same checked input and actual frozen output.
	let digest = |bit: u64, procedure_bit: u64| -> Result<_> {
		let mut common = Common::new(&inputs, deployment, limits().work)?;
		let mut angles = vec![];
		let mut actuals = vec![];
		let bits = 0.25f64.tan().to_bits();
		let changed = ScalarValue::floating(FloatWidth::F64, f64::from_bits(bits ^ procedure_bit))?;
		let pending = env.resources.close_coherent(
			source.clone(),
			&dispatch,
			&inputs,
			Standalone(deployment),
			None,
			|event| {
				if let AdmissionEvent::GateAngle(value) = event {
					angles.push(value.to_bits());
					common.observe(AdmissionEvent::GateAngle(f64::from_bits(
						value.to_bits() ^ bit,
					)))
				} else if let AdmissionEvent::ProcedureValue([value]) = event {
					actuals.push(*value);
					common.observe(AdmissionEvent::ProcedureValue(&[changed]))
				} else {
					common.observe(event)
				}
			},
		)?;
		verify_eq!(angles, [bits])?;
		verify_eq!(
			actuals,
			[ScalarValue::floating(FloatWidth::F64, 0.25f64.tan())?]
		)?;
		verify_eq!(
			pending.output().outputs["value"]
				.as_scalar()
				.or_fail()?
				.to_i128()?,
			42
		)?;
		Ok(common
			.finish(
				&pending,
				limits().output_bytes,
				inputs.remaining_in(&env.resources).available,
			)?
			.0)
	};
	let original = compare(&env, source.clone(), deployment, None, limits())?;
	verify_eq!(original, digest(0, 0)?)?;
	verify_ne!(original, digest(1, 0)?)?;
	verify_ne!(original, digest(0, 1)?)?;
	verify_eq!(original, digest(0, 0)?)
}

#[gtest]
fn encoded_limit_uses_the_source_balance_before_plan_resources() -> Result<()> {
	use quest_compile::language::quantum::RetainedStorage;
	use quest_compile::{
		__macro_support::{Arguments, Template},
		language::{SourceId, SourceMap, SourceSnapshot, syntax},
	};
	// Six header words, one length and name, three scalar words.
	const NAME: usize = 1 << 20;
	const ENCODED: usize = 6 * 8 + 8 + NAME + 3 * 8;
	let env = Environment::builder()
		.memory_budget(crate::MemoryBudget::new(32 << 20))
		.build()?;
	let resources = &env.resources;
	let state = env.state_vector(QubitCount::new(1)?)?;
	let deployment = state.deployment().compiler_snapshot()?;
	let slot = resources.reserve(size_of::<Prepared>())?;
	let before = env.allocated_bytes();
	let name = "a".repeat(NAME);
	let text = format!("qubit q; h q; output bool {name}=true;");
	let file = SourceSnapshot::new(SourceId::new(1), "long.qasm", text);
	let tokens = syntax::lex(&file, syntax::ParseLimits::default())?;
	let template = Template::load(&tokens, SourceMap::try_from(vec![file])?, vec![])?;
	let source = template.invoke(Arguments::new(0, 0)?)?;
	let dispatch = prepare_dispatch(
		source.verified().runnable().or_fail()?,
		InterpreterLimits::default(),
	)?;
	let original = source.original().retained_bytes_with(
		&mut RetainedStorage::for_publication(),
		CompileLimits::default(),
	)?;
	let heap = dispatch
		.retained_bytes()
		.checked_sub(size_of_val(&dispatch))
		.or_fail()?;
	let exact = original
		.checked_add(heap)
		.or_fail()?
		.checked_add(dispatch.output_storage().or_fail()?)
		.or_fail()?
		.checked_add(4 * ENCODED)
		.or_fail()?;
	let spare = resources
		.preparation_inputs()?
		.available
		.checked_sub(exact)
		.or_fail()?;
	let attempt = |pressure| -> crate::Result<_> {
		let _other = resources.reserve(pressure)?;
		let admitted = resources.admit_coherent(
			source.clone(),
			&dispatch,
			Placement {
				deployment,
				rank: 0,
				ranks: 1,
				slot: &slot,
			},
			None,
			Limits {
				work: usize::MAX,
				output_bytes: usize::MAX,
			},
		)?;
		Ok(*admitted.digest())
	};
	let expected = attempt(spare)?;
	verify_true!(
		matches!(attempt(spare.checked_add(1).or_fail()?), Err(crate::Error::Budget { requested: ENCODED, available }) if available == ENCODED - 1)
	)?;
	verify_eq!(env.allocated_bytes(), before)?;
	verify_eq!(attempt(spare)?, expected)?;
	verify_eq!(env.allocated_bytes(), before)
}
