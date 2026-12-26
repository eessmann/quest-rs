//! Coherent region admission, materialization and run-token execution.
use super::controls::{NativeControls, control_profile, quantum_controls};
use super::gate::StaticGate;
use super::matrix::execute_matrix;
use crate::preparation::{
	ChannelId, MatrixId, NumericalRunToken, NumericalStamp, OracleId, Pools, PreparationInputs,
	RegisterShape, Requests, ResetId,
};
use crate::{
	Error, Outcome, QubitCount, Result,
	environment::Reservation,
	error::BackendResult,
	register::{Register, RegisterKind},
	values::reserve_vec,
};
use cxx::UniquePtr;
use quest_compile::language::vm::QuantumControl;
use quest_compile::{GateAction, Operation, RegionPlan};

/// One instruction with the ledger ids its requests returned, built in the walk.
enum PreparedOp {
	Oracle {
		body: OracleId,
		targets: Vec<usize>,
		controls: Vec<QuantumControl>,
		adjoint: bool,
	},
	Gate(StaticGate),
	Measure {
		qubit: usize,
		bit: usize,
	},
	Barrier,
	Numerical {
		variant: MatrixId,
		targets: Vec<i32>,
	},
	Channel {
		channel: ChannelId,
		targets: Vec<i32>,
	},
	Reset {
		target: usize,
		map: ResetId,
	},
	Conditional {
		bit: usize,
		expected: bool,
		operation: Box<Self>,
	},
}

/// Native resources prepared transactionally. A failed run leaves the register
/// indeterminate and reports the failing instruction and per-qubit progress.
pub struct PreparedRegion<'env> {
	pools: Pools,
	operations: Vec<PreparedOp>,
	/// Retained scratch, charged in the ledger and cleared at the start of each run.
	bits: Vec<bool>,
	stamp: NumericalStamp<'env>,
	_reservation: Reservation<'env>,
	_plan: RegionPlan,
}
impl crate::environment::RuntimeResources {
	/// Preparation admission: walk the plan once into ledger requests, building each
	/// prepared op with its ids in place, then reserve what the ledger admitted.
	/// `inputs` is the caller's one native read; nothing native is allocated here.
	pub(crate) fn admit_plan(
		&self,
		plan: RegionPlan,
		inputs: &PreparationInputs,
		library: Option<&mut quest_compile::dispatch_recipe::GateRecipeLibrary>,
	) -> Result<AdmittedPlan<'_>> {
		self.admit_plan_with_deployment(plan, inputs, library, None)
	}
	pub(crate) fn admit_plan_with_deployment(
		&self,
		plan: RegionPlan,
		inputs: &PreparationInputs,
		library: Option<&mut quest_compile::dispatch_recipe::GateRecipeLibrary>,
		required_deployment: Option<quest_compile::DeploymentSnapshot>,
	) -> Result<AdmittedPlan<'_>> {
		QubitCount::new(plan.num_qubits())?;
		let mut requests = Requests::new(inputs, plan.num_qubits())?.with_library(library);
		requests.fixed(
			plan.instructions()
				.len()
				.checked_mul(
					const {
						size_of::<quest_compile::Instruction>()
							+ size_of::<PreparedOp>()
							+ size_of::<UniquePtr<quest_sys::KrausMap>>()
					},
				)
				.ok_or(Error::Overflow)?,
		)?;
		requests.fixed(plan.provenance().retained_bytes()?)?;
		requests.scratch(plan.num_bits())?;
		let mut operations = reserve_vec(plan.instructions().len())?;
		for instruction in plan.instructions() {
			let source = instruction.source().map_or(0, |span| span.source().len());
			requests.fixed(
				instruction
					.angle_target_storage_bytes()?
					.checked_add(source)
					.ok_or(Error::Overflow)?,
			)?;
			operations.push(walk(instruction.operation(), &mut requests)?);
		}
		let mut bits = reserve_vec(plan.num_bits())?;
		bits.resize(plan.num_bits(), false);
		let admitted = requests.admit()?;
		let (reservation, uploads) = admitted.reserve(self)?;
		let stamp = NumericalStamp::new(
			self,
			plan.num_qubits(),
			&admitted,
			inputs,
			required_deployment,
		);
		Ok(AdmittedPlan {
			plan,
			operations,
			bits,
			admitted,
			stamp,
			reservation,
			_uploads: uploads,
		})
	}
}
/// An admitted region: its prepared ops, ledger, stamp and reservation, and no
/// native handle.
pub struct AdmittedPlan<'env> {
	plan: RegionPlan,
	operations: Vec<PreparedOp>,
	bits: Vec<bool>,
	admitted: crate::preparation::Admitted,
	stamp: NumericalStamp<'env>,
	reservation: Reservation<'env>,
	_uploads: Reservation<'env>,
}
impl<'env> AdmittedPlan<'env> {
	#[cfg(any(test, all(feature = "mpi", quest_native_mpi)))]
	pub(crate) const fn preparation_report(&self) -> crate::PreparationReport {
		self.admitted.preparation_report()
	}
	/// Every signed descriptor's physical pair, numbered by first request.
	pub(crate) fn matrix_pair_ids(&self) -> impl ExactSizeIterator<Item = usize> {
		self.admitted.matrix_pair_ids()
	}

	#[cfg(feature = "qsvt")]
	pub(crate) fn dispatch_scratch(&self) -> Result<Reservation<'_>> {
		self.stamp
			.environment()
			.reserve(self.admitted.dispatch_scratch_bytes())
	}
	#[cfg(feature = "qsvt")]
	pub(crate) const fn plan(&self) -> &RegionPlan {
		&self.plan
	}
	#[cfg(feature = "qsvt")]
	pub(crate) const fn stamp(&self) -> &NumericalStamp<'env> {
		&self.stamp
	}
	/// Only native allocation happens here: a collective caller runs it after its
	/// commit point.
	pub(crate) fn materialize(self) -> Result<PreparedRegion<'env>> {
		Ok(PreparedRegion {
			pools: self.admitted.materialize()?,
			operations: self.operations,
			bits: self.bits,
			stamp: self.stamp,
			_reservation: self.reservation,
			_plan: self.plan,
		})
	}
}
impl<'env> PreparedRegion<'env> {
	/// Distinct shared canonical oracle bodies retained in native preparation.
	#[must_use]
	#[cfg(all(feature = "mpi", quest_native_mpi))]
	pub const fn prepared_oracle_bodies(&self) -> usize {
		self.pools.oracle_bodies()
	}
	#[cfg(all(feature = "mpi", quest_native_mpi))]
	pub(crate) const fn prepared_matrix_variants(&self) -> usize {
		self.pools.matrix_variants()
	}
	#[cfg(all(feature = "mpi", quest_native_mpi))]
	pub(crate) const fn prepared_matrix_pairs(&self) -> usize {
		self.pools.matrix_pairs()
	}
	#[cfg(feature = "qsvt")]
	pub(crate) const fn stamp(&self) -> &NumericalStamp<'env> {
		&self.stamp
	}
	/// Run admission, pure: the caller reads the current fingerprint.
	pub(crate) fn admit_run(
		&self,
		register: RegisterShape<'_>,
		current: &quest_sys::NumericalFingerprint,
	) -> Result<NumericalRunToken<'env>> {
		self.stamp.admit_run(register, current)
	}
	/// Run with the token of this region's own run admission, or of the root that
	/// covers it.
	pub(crate) fn run_admitted<K: RegisterKind>(
		&mut self,
		register: &mut Register<'_, K>,
		token: &NumericalRunToken<'_>,
	) -> Result<()> {
		self.stamp
			.verify_token(token, RegisterShape::of(register))?;
		register.run_admitted(|register| {
			self.bits.fill(false);
			let mut completed_measurements = 0usize;
			let mut completed_resets = 0usize;
			for (index, operation) in self.operations.iter().enumerate() {
				let completion = execute(operation, register, &mut self.bits, &mut self.pools)
					.map_err(|source| Error::Execution {
						instruction: index,
						completed_measurements,
						completed_resets,
						source: Box::new(source),
					})?;
				// Each operation, including a nested conditional, completes at most one.
				match completion {
					Completion::Measurement => {
						completed_measurements = completed_measurements.saturating_add(1);
					}
					Completion::Reset => completed_resets = completed_resets.saturating_add(1),
					Completion::Other => {}
				}
			}
			Ok(())
		})
	}
}
/// The one walk: charge, request, build. Operand storage is charged once per
/// instruction; `walk_native` charges what each prepared op adds.
fn walk(op: &Operation, requests: &mut Requests<'_>) -> Result<PreparedOp> {
	requests.fixed(op.operand_storage_bytes()?)?;
	walk_native(op, requests)
}
#[expect(
	clippy::too_many_lines,
	reason = "One walk charges, requests and builds the prepared op for every operation kind"
)]
fn walk_native(op: &Operation, requests: &mut Requests<'_>) -> Result<PreparedOp> {
	let control_bytes = |count: usize| {
		count
			.checked_mul(const { 3 * size_of::<i32>() + size_of::<usize>() })
			.ok_or(Error::Overflow)
	};
	let target_bytes = |count: usize| count.checked_mul(size_of::<i32>()).ok_or(Error::Overflow);
	let wires = |qubits: &[quest_compile::QubitId], capacity| -> Result<Vec<i32>> {
		let mut result = reserve_vec(capacity)?;
		for qubit in qubits {
			result.push(i32::try_from(qubit.index()).map_err(|_| Error::Overflow)?);
		}
		Ok(result)
	};
	match op {
		Operation::Oracle {
			fragment,
			targets,
			controls,
		} => {
			requests.fixed(
				control_bytes(controls.len())?
					.checked_add(target_bytes(targets.len())?)
					.and_then(|n| n.checked_add(targets.len().checked_mul(size_of::<usize>())?))
					.ok_or(Error::Overflow)?,
			)?;
			Ok(PreparedOp::Oracle {
				body: requests.oracle(fragment, &control_profile(controls))?,
				targets: targets.iter().map(|target| target.index()).collect(),
				controls: quantum_controls(controls),
				adjoint: fragment.is_adjoint(),
			})
		}
		Operation::Gate {
			gate,
			targets,
			controls,
		} => {
			requests.fixed(StaticGate::operand_bytes(targets.len(), controls.len())?)?;
			let targets = wires(targets, targets.len())?;
			let controls = NativeControls::new(controls, targets.first().copied())?;
			Ok(PreparedOp::Gate(StaticGate::new(
				requests,
				&GateAction::Gate(gate.clone()),
				targets,
				controls,
			)?))
		}
		Operation::GlobalPhase { radians, controls } => {
			requests.fixed(StaticGate::operand_bytes(0, controls.len())?)?;
			Ok(PreparedOp::Gate(StaticGate::new(
				requests,
				&GateAction::GlobalPhase(*radians),
				Vec::new(),
				NativeControls::new(controls, None)?,
			)?))
		}
		Operation::Barrier { qubits } => {
			requests.fixed(target_bytes(qubits.len())?)?;
			Ok(PreparedOp::Barrier)
		}
		Operation::Numerical {
			matrix,
			targets,
			controls,
		} => {
			let width = matrix
				.num_qubits()
				.checked_add(controls.len())
				.ok_or(Error::Overflow)?;
			requests.fixed(target_bytes(width.max(1))?)?;
			let variant = requests.matrix(matrix, &control_profile(controls))?;
			let mut native_targets = wires(targets, width.max(1))?;
			for control in controls.iter() {
				native_targets
					.push(i32::try_from(control.qubit().index()).map_err(|_| Error::Overflow)?);
			}
			if native_targets.is_empty() {
				native_targets.push(0);
			}
			Ok(PreparedOp::Numerical {
				variant,
				targets: native_targets,
			})
		}
		Operation::Channel { kraus, targets } => {
			requests.fixed(target_bytes(targets.len().max(1))?)?;
			Ok(PreparedOp::Channel {
				channel: requests.channel(kraus)?,
				targets: if targets.is_empty() {
					vec![0]
				} else {
					wires(targets, targets.len())?
				},
			})
		}
		Operation::Reset { qubit } => Ok(PreparedOp::Reset {
			target: qubit.index(),
			map: requests.reset()?,
		}),
		Operation::Conditional {
			bit,
			expected,
			operation,
		} => {
			requests.fixed(size_of::<PreparedOp>())?;
			Ok(PreparedOp::Conditional {
				bit: bit.index(),
				expected: *expected,
				operation: Box::new(walk_native(operation, requests)?),
			})
		}
		Operation::Measure { qubit, bit } => Ok(PreparedOp::Measure {
			qubit: qubit.index(),
			bit: bit.index(),
		}),
	}
}
enum Completion {
	Measurement,
	Reset,
	Other,
}

fn execute<K: RegisterKind>(
	op: &PreparedOp,
	register: &mut Register<'_, K>,
	bits: &mut [bool],
	pools: &mut Pools,
) -> Result<Completion> {
	match op {
		PreparedOp::Oracle {
			body,
			targets,
			controls,
			adjoint,
		} => pools.run_oracle(*body, targets, controls, *adjoint, register)?,
		PreparedOp::Numerical { variant, targets } => {
			execute_matrix(pools.matrix(*variant)?, register, targets, false)?;
		}
		PreparedOp::Channel { channel, targets } => {
			quest_sys::mix_kraus_map(register.pin(), targets, pools.channel(*channel)?)
				.context("applying density channel")?;
		}
		PreparedOp::Reset { target, map } => {
			if register.is_density() {
				quest_sys::mix_kraus_map(
					register.pin(),
					&[i32::try_from(*target).map_err(|_| Error::Overflow)?],
					pools.reset(*map)?,
				)
				.context("resetting density qubit")?;
			} else if register.measure(*target)? == Outcome::One {
				register.x(*target)?;
			}
			return Ok(Completion::Reset);
		}
		PreparedOp::Conditional {
			bit,
			expected,
			operation,
		} => {
			if *bits.get(*bit).ok_or(Error::Value("invalid prepared bit"))? == *expected {
				return execute(operation, register, bits, pools);
			}
		}
		PreparedOp::Gate(gate) => gate.execute(register)?,
		PreparedOp::Measure { qubit, bit } => {
			*bits
				.get_mut(*bit)
				.ok_or(Error::Value("invalid prepared bit"))? = register.measure(*qubit)?.as_bool();
			return Ok(Completion::Measurement);
		}
		PreparedOp::Barrier => {}
	}
	Ok(Completion::Other)
}

#[cfg(test)]
mod walk_tests {
	use super::*;
	use crate::Complex64;
	use crate::preparation::{
		Requests,
		ledger_tests::{self, Request, ReturnedIds, fail},
	};
	use googletest::prelude::*;
	use quest_compile::{
		Control, ControlState, MatrixPolicy, NumericalOperator, QuantumRegionBuilder,
	};

	fn cyclic_shift() -> crate::Result<NumericalOperator> {
		let matrix = faer::Mat::from_fn(32, 32, |row, col| {
			Complex64::new(f64::from(row == (col.wrapping_add(1) & 31)), 0.0)
		});
		Ok(NumericalOperator::from_view(
			matrix.as_ref(),
			MatrixPolicy::default(),
		)?)
	}

	/// The walk charges a conditional's own slot, and its numerical operation shares
	/// one variant only with occurrences under the same control profile.
	#[gtest]
	fn conditional_numerical_occurrences_reuse_only_matching_control_profile()
	-> googletest::Result<()> {
		let environment = crate::Environment::builder().build()?;
		let inputs = environment.resources.preparation_inputs()?;
		let builder = QuantumRegionBuilder::new(6, 1)?;
		let targets = (0..5)
			.map(|index| builder.qubit(index))
			.collect::<std::result::Result<Vec<_>, _>>()?;
		let control = builder.qubit(5)?;
		let bit = builder.bit(0)?;
		let matrix = cyclic_shift()?;
		let wrapped = |state| Operation::Conditional {
			bit,
			expected: false,
			operation: Box::new(Operation::Numerical {
				matrix: matrix.clone(),
				targets: targets.clone().into(),
				controls: vec![Control::new(control, state)].into(),
			}),
		};
		let mut requests = Requests::new(&inputs, 6)?;
		let mut charge = |op: &Operation| -> crate::Result<usize> {
			let before = requests.charged()?;
			walk(op, &mut requests)?;
			requests
				.charged()?
				.checked_sub(before)
				.ok_or(Error::Overflow)
		};
		let first = charge(&wrapped(ControlState::Zero))?;
		let repeated = charge(&wrapped(ControlState::Zero))?;
		let other_profile = charge(&wrapped(ControlState::One))?;
		// A 64x64 dense native pair has at least 64^2 * 16 bytes of payload; a repeat
		// is charged only its own slot, operands and targets.
		expect_that!(first, gt(65_536));
		expect_that!(repeated, ge(size_of::<PreparedOp>()));
		expect_that!(repeated, lt(1_000));
		expect_that!(other_profile, gt(65_536));
		Ok(())
	}

	/// The plan operation that makes this request, on wires moved up by `shift`. Scratch and
	/// fixed bytes are charged by the walk itself, never by an operation.
	fn operation(
		request: &Request,
		shift: usize,
		fixtures: &ledger_tests::Fixtures,
		builder: &QuantumRegionBuilder,
	) -> crate::Result<Option<Operation>> {
		let targets = |count: usize| {
			(shift..)
				.take(count)
				.map(|index| builder.qubit(index))
				.collect::<std::result::Result<Vec<_>, _>>()
		};
		let controls = |profile: &[bool]| {
			(ledger_tests::FIRST_CONTROL..)
				.zip(profile)
				.map(|(index, &positive)| {
					let state = if positive {
						ControlState::One
					} else {
						ControlState::Zero
					};
					Ok(Control::new(builder.qubit(index)?, state))
				})
				.collect::<crate::Result<Vec<_>>>()
		};
		Ok(Some(match request {
			Request::Matrix(index, profile) => {
				let matrix = fixtures.matrix(*index).clone();
				Operation::Numerical {
					targets: targets(matrix.num_qubits())?.into(),
					matrix,
					controls: controls(profile)?.into(),
				}
			}
			Request::Channel(index) => Operation::Channel {
				kraus: std::sync::Arc::clone(fixtures.channel(*index)),
				targets: targets(fixtures.channel_width(*index))?.into(),
			},
			Request::Reset => Operation::Reset {
				qubit: builder.qubit(shift)?,
			},
			Request::Oracle(index, profile) => {
				let fragment = fixtures.oracle(*index).clone();
				Operation::Oracle {
					targets: targets(fragment.num_qubits())?.into(),
					fragment,
					controls: controls(profile)?.into(),
				}
			}
			Request::Scratch(_) | Request::Fixed(_) => return Ok(None),
		}))
	}

	/// Walk-drift check: random operations of every kind, on moved wires and each with or
	/// without a condition. The walk stores one id per key whatever wraps the operation,
	/// and each stored id addresses the handle materialized for its key.
	#[gtest]
	fn random_operations_store_the_ids_of_the_handles_they_need() -> googletest::Result<()> {
		use proptest::prelude::*;
		let environment = crate::Environment::builder().build()?;
		let fixtures = ledger_tests::fixtures()?;
		let builder = QuantumRegionBuilder::new(ledger_tests::WIDTH, 1)?;
		let bit = builder.bit(0)?;
		let step = (
			ledger_tests::request(),
			0..2_usize,
			proptest::option::of(any::<bool>()),
		);
		ledger_tests::check_random_walks(step, |plan, gpu| {
			let mut snapshot = ledger_tests::inputs(usize::MAX);
			snapshot.gpu = gpu;
			let mut requests = Requests::new(&snapshot, ledger_tests::WIDTH).map_err(fail)?;
			let mut ids = ReturnedIds::default();
			for (request, shift, condition) in plan {
				let Some(mut planned) =
					operation(&request, shift, &fixtures, &builder).map_err(fail)?
				else {
					continue;
				};
				if let Some(expected) = condition {
					planned = Operation::Conditional {
						bit,
						expected,
						operation: Box::new(planned),
					};
				}
				let mut prepared = walk(&planned, &mut requests).map_err(fail)?;
				if let Some(condition) = condition {
					let PreparedOp::Conditional {
						bit: 0,
						expected,
						operation,
					} = prepared
					else {
						return Err(fail("a conditional lost its condition"));
					};
					prop_assert_eq!(expected, condition);
					prepared = *operation;
				}
				match (request, prepared) {
					(Request::Matrix(index, profile), PreparedOp::Numerical { variant, .. }) => {
						ids.matrix(index, profile, variant)?;
					}
					(Request::Channel(index), PreparedOp::Channel { channel, .. }) => {
						ids.channel(index, channel)?;
					}
					(Request::Reset, PreparedOp::Reset { map, .. }) => ids.reset(map),
					(Request::Oracle(index, profile), PreparedOp::Oracle { body, .. }) => {
						ids.oracle(index, profile, body)?;
					}
					_ => return Err(fail("the walk prepared another kind of operation")),
				}
			}
			ids.check(requests, &fixtures, &environment, gpu)
		})
	}

	/// A materialized variant is built for one target count and rejects any other.
	#[gtest]
	fn a_matrix_variant_rejects_a_target_count_it_was_not_built_for() -> googletest::Result<()> {
		let environment = crate::Environment::builder().build()?;
		let inputs = environment.resources.preparation_inputs()?;
		let swap = faer::Mat::from_fn(2, 2, |row, col| Complex64::new(f64::from(row != col), 0.0));
		let diagonal =
			faer::Mat::from_fn(2, 2, |row, col| Complex64::new(f64::from(row == col), 0.0));
		let mut requests = Requests::new(&inputs, 2)?;
		let ids = [
			requests.matrix(
				&NumericalOperator::from_view(swap.as_ref(), MatrixPolicy::default())?,
				&[],
			)?,
			requests.matrix(
				&NumericalOperator::from_view(diagonal.as_ref(), MatrixPolicy::default())?,
				&[],
			)?,
		];
		let pools = requests.admit()?.materialize()?;
		let mut register = environment.state_vector(QubitCount::new(2)?)?;
		for id in ids {
			let variant = pools.matrix(id)?;
			expect_true!(matches!(
				execute_matrix(variant, &mut register, &[0, 1], false),
				Err(Error::Value(_))
			));
			expect_true!(execute_matrix(variant, &mut register, &[1], false).is_ok());
		}
		Ok(())
	}
}
