//! Prepare and execute finite regions and structured programs on `QuEST`.
mod gate;
mod structured;
#[cfg(any(feature = "qsvt", all(feature = "mpi", quest_native_mpi)))]
use gate::StaticGate;
pub use gate::{apply_action, execute_recipe};
pub use structured::{PreparedProgram, SampleResult};

#[cfg(any(feature = "qsvt", all(feature = "mpi", quest_native_mpi)))]
use crate::preparation::{
	ChannelId, MatrixId, NumericalStamp, OracleId, Pools, PreparationInputs, RegisterShape,
	Requests, ResetId, RunToken,
};
use crate::{Complex64, Error, Result};
#[cfg(any(feature = "qsvt", all(feature = "mpi", quest_native_mpi)))]
use crate::{Outcome, QubitCount, environment::Reservation};
use crate::{
	error::BackendResult,
	register::{Register, RegisterKind},
	values::reserve_vec,
};
use cxx::UniquePtr;
use quest_compile::language::vm::QuantumControl;
use quest_compile::{Control, ControlState, dispatch_recipe::MatrixRecipe};
#[cfg(any(feature = "qsvt", all(feature = "mpi", quest_native_mpi)))]
use quest_compile::{GateAction, Operation, RegionPlan};

/// Each control's signed state, in order: the control profile of a matrix variant.
pub fn control_profile(controls: &[Control]) -> Vec<bool> {
	controls
		.iter()
		.map(|control| control.state() == ControlState::One)
		.collect()
}

/// Each control as the interpreter's signed control.
pub fn quantum_controls(controls: &[Control]) -> Vec<QuantumControl> {
	controls
		.iter()
		.map(|control| QuantumControl {
			qubit: control.qubit().index(),
			positive: control.state() == ControlState::One,
		})
		.collect()
}

/// Numerical evidence must meet the frozen native validation threshold before allocation.
pub fn admit_native_unitary(matrix: &quest_compile::NumericalOperator, epsilon: f64) -> Result<()> {
	if !matrix.is_diagonal()
		&& let Some(evidence) = matrix.unitary_evidence()
		&& (!epsilon.is_finite() || epsilon < 0.0 || evidence.residual() > epsilon)
	{
		return Err(Error::Value(
			"unitary evidence exceeds native validation epsilon",
		));
	}
	Ok(())
}

#[derive(Clone, Copy)]
pub struct MatrixDispatch<'a> {
	pub(crate) pair: &'a NativeMatrix,
	pub(crate) states: &'a [i32],
}
pub enum NativeMatrix {
	Dense {
		forward: UniquePtr<quest_sys::CompMatr>,
		adjoint: UniquePtr<quest_sys::CompMatr>,
		qubits: usize,
	},
	UnitaryDense {
		forward: UniquePtr<quest_sys::CompMatr>,
		adjoint: UniquePtr<quest_sys::CompMatr>,
		target_count: usize,
	},
	Diagonal {
		forward: UniquePtr<quest_sys::DiagMatr>,
		adjoint: UniquePtr<quest_sys::DiagMatr>,
		qubits: usize,
	},
}
pub struct NativeControls {
	pub(crate) wires: Vec<i32>,
	pub(crate) states: Vec<i32>,
	pub(crate) zeros: Vec<usize>,
	pub(crate) phase_targets: Vec<i32>,
}
impl NativeControls {
	#[cfg(any(feature = "qsvt", all(feature = "mpi", quest_native_mpi)))]
	fn new(controls: &[Control], target: Option<i32>) -> Result<Self> {
		let mut result = Self::with_capacity(controls.len(), target.is_some())?;
		result.load(
			controls.iter().map(|control| {
				Ok((
					i32::try_from(control.qubit().index()).map_err(|_| Error::Overflow)?,
					control.state() == ControlState::One,
				))
			}),
			target,
		)?;
		Ok(result)
	}
	pub(crate) fn with_capacity(count: usize, extra_target: bool) -> Result<Self> {
		Ok(Self {
			wires: reserve_vec(count)?,
			states: reserve_vec(count)?,
			zeros: reserve_vec(count)?,
			phase_targets: reserve_vec(
				count
					.checked_add(usize::from(extra_target))
					.ok_or(Error::Overflow)?,
			)?,
		})
	}
	/// Reuse admitted scratch; never allocate while dispatching an instruction.
	pub(crate) fn load(
		&mut self,
		controls: impl Iterator<Item = Result<(i32, bool)>>,
		target: Option<i32>,
	) -> Result<()> {
		self.wires.clear();
		self.states.clear();
		self.zeros.clear();
		self.phase_targets.clear();
		for control in controls {
			let (wire, positive) = control?;
			let index = usize::try_from(wire).map_err(|_| Error::Overflow)?;
			if self.wires.len() == self.wires.capacity()
				|| self.states.len() == self.states.capacity()
				|| self.phase_targets.len() == self.phase_targets.capacity()
				|| (!positive && self.zeros.len() == self.zeros.capacity())
			{
				return Err(Error::Value("control scratch capacity exceeded"));
			}
			self.wires.push(wire);
			self.states.push(i32::from(positive));
			self.phase_targets.push(wire);
			if !positive {
				self.zeros.push(index);
			}
		}
		if let Some(target) = target {
			if self.phase_targets.len() == self.phase_targets.capacity() {
				return Err(Error::Value("phase scratch capacity exceeded"));
			}
			self.phase_targets.push(target);
		}
		Ok(())
	}
}
/// One instruction with the ledger ids its requests returned, built in the walk.
#[cfg(any(feature = "qsvt", all(feature = "mpi", quest_native_mpi)))]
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

/// Native resources prepared transactionally. Execution can modify a register
/// before an error; errors identify the completed instruction prefix.
#[cfg(any(feature = "qsvt", all(feature = "mpi", quest_native_mpi)))]
pub struct PreparedRegion<'env> {
	pools: Pools,
	operations: Vec<PreparedOp>,
	/// Retained scratch, charged in the ledger and cleared at the start of each run.
	bits: Vec<bool>,
	stamp: NumericalStamp<'env>,
	_reservation: Reservation<'env>,
	_plan: RegionPlan,
}
#[cfg(any(feature = "qsvt", all(feature = "mpi", quest_native_mpi)))]
impl crate::environment::RuntimeResources {
	/// Preparation admission: walk the plan once into ledger requests, building each
	/// prepared op with its ids in place, then reserve what the ledger admitted.
	/// `inputs` is the caller's one native read; nothing native is allocated here.
	#[cfg(any(test, feature = "qsvt"))]
	pub(crate) fn admit_plan(
		&self,
		plan: RegionPlan,
		inputs: &PreparationInputs,
	) -> Result<AdmittedPlan<'_>> {
		self.admit_plan_with_library(plan, inputs, None)
	}

	pub(crate) fn admit_plan_with_library(
		&self,
		plan: RegionPlan,
		inputs: &PreparationInputs,
		library: Option<&mut quest_compile::dispatch_recipe::GateRecipeLibrary>,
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
		let reservation = self.reserve(admitted.bytes()?)?;
		let stamp = NumericalStamp::new(self, plan.num_qubits(), &admitted, inputs);
		Ok(AdmittedPlan {
			plan,
			operations,
			bits,
			admitted,
			stamp,
			reservation,
		})
	}
}
/// An admitted region: its prepared ops, ledger, stamp and reservation, and no
/// native handle.
#[cfg(any(feature = "qsvt", all(feature = "mpi", quest_native_mpi)))]
pub struct AdmittedPlan<'env> {
	plan: RegionPlan,
	operations: Vec<PreparedOp>,
	bits: Vec<bool>,
	admitted: crate::preparation::Admitted,
	stamp: NumericalStamp<'env>,
	reservation: Reservation<'env>,
}
#[cfg(any(feature = "qsvt", all(feature = "mpi", quest_native_mpi)))]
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
#[cfg(any(feature = "qsvt", all(feature = "mpi", quest_native_mpi)))]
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
	) -> Result<RunToken<'env>> {
		self.stamp.admit_run(register, current)
	}
	/// Run with the token of this region's own run admission, or of the root that
	/// covers it.
	pub(crate) fn run_admitted<K: RegisterKind>(
		&mut self,
		register: &mut Register<'_, K>,
		token: &RunToken<'_>,
	) -> Result<()> {
		debug_assert!(
			self.stamp.accepts(token) && token.is_for(RegisterShape::of(register)),
			"a region runs only on a register its run admission admitted"
		);
		self.bits.fill(false);
		for (index, operation) in self.operations.iter().enumerate() {
			execute(operation, register, &mut self.bits, &mut self.pools).map_err(|source| {
				Error::Execution {
					instruction: index,
					completed: index,
					source: Box::new(source),
				}
			})?;
		}
		Ok(())
	}
}
/// The one walk: charge, request, build. Operand storage is charged once per
/// instruction; `walk_native` charges what each prepared op adds.
#[cfg(any(feature = "qsvt", all(feature = "mpi", quest_native_mpi)))]
fn walk(op: &Operation, requests: &mut Requests<'_>) -> Result<PreparedOp> {
	requests.fixed(op.operand_storage_bytes()?)?;
	walk_native(op, requests)
}
#[cfg(any(feature = "qsvt", all(feature = "mpi", quest_native_mpi)))]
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
pub fn prepare_kraus(
	kraus: &[quest_compile::NumericalOperator],
) -> Result<UniquePtr<quest_sys::KrausMap>> {
	let dim = kraus
		.first()
		.ok_or(Error::Value("empty Kraus channel"))?
		.dimension()
		.max(2);
	let mut values = reserve_vec(
		dim.checked_mul(dim)
			.and_then(|n| n.checked_mul(kraus.len()))
			.ok_or(Error::Overflow)?,
	)?;
	for matrix in kraus {
		for r in 0..dim {
			for c in 0..dim {
				let v = if matrix.dimension() == 1 {
					if r == c {
						matrix.view()[(0, 0)]
					} else {
						Complex64::new(0., 0.)
					}
				} else {
					matrix.view()[(r, c)]
				};
				values.push(quest_sys::QuestComplex { re: v.re, im: v.im });
			}
		}
	}
	let mut map = quest_sys::create_kraus_map(
		i32::try_from(dim.ilog2()).map_err(|_| Error::Overflow)?,
		i32::try_from(kraus.len()).map_err(|_| Error::Overflow)?,
	)
	.context("allocating Kraus channel")?;
	quest_sys::set_kraus_map_flat(
		map.pin_mut(),
		&values,
		i32::try_from(kraus.len()).map_err(|_| Error::Overflow)?,
		i64::try_from(dim).map_err(|_| Error::Overflow)?,
	)
	.context("transferring Kraus channel")?;
	Ok(map)
}

/// Both row-major transfers and all conversions are prepared before collective
/// commit. Materialization only creates and fills the two native handles.
pub struct MatrixUpload {
	forward: Vec<quest_sys::QuestComplex>,
	adjoint: Vec<quest_sys::QuestComplex>,
	qubits: usize,
	width: i32,
	dimension: i64,
	diagonal: bool,
	native_controls: bool,
}
impl MatrixUpload {
	pub(crate) fn new(recipe: MatrixRecipe<'_>) -> Result<Self> {
		let dim = recipe.native_dimension();
		let entries = if recipe.is_diagonal() {
			dim
		} else {
			dim.checked_mul(dim).ok_or(Error::Overflow)?
		};
		let mut forward = reserve_vec(entries)?;
		let mut adjoint = reserve_vec(entries)?;
		let mut push = |row, col| {
			let v = recipe.value(row, col);
			forward.push(quest_sys::QuestComplex { re: v.re, im: v.im });
			let v = recipe.adjoint_value(row, col);
			adjoint.push(quest_sys::QuestComplex { re: v.re, im: v.im });
		};
		for row in 0..dim {
			if recipe.is_diagonal() {
				push(row, row);
			} else {
				for col in 0..dim {
					push(row, col);
				}
			}
		}
		Ok(Self {
			forward,
			adjoint,
			qubits: usize::try_from(dim.ilog2()).map_err(|_| Error::Overflow)?,
			width: i32::try_from(dim.ilog2()).map_err(|_| Error::Overflow)?,
			dimension: i64::try_from(dim).map_err(|_| Error::Overflow)?,
			diagonal: recipe.is_diagonal(),
			native_controls: recipe.uses_native_controls(),
		})
	}
	pub(crate) fn materialize(&self) -> Result<NativeMatrix> {
		let qubits = self.qubits;
		if self.diagonal {
			let upload = |values| -> Result<_> {
				let mut native = quest_sys::create_diag_matr(self.width)
					.context("allocating native diagonal")?;
				quest_sys::set_diag_matr(native.pin_mut(), values)
					.context("transferring native diagonal")?;
				Ok(native)
			};
			return Ok(NativeMatrix::Diagonal {
				forward: upload(&self.forward)?,
				adjoint: upload(&self.adjoint)?,
				qubits,
			});
		}
		let forward = upload_dense(&self.forward, self.width, self.dimension)?;
		let adjoint = upload_dense(&self.adjoint, self.width, self.dimension)?;
		Ok(if self.native_controls {
			NativeMatrix::UnitaryDense {
				forward,
				adjoint,
				target_count: qubits,
			}
		} else {
			NativeMatrix::Dense {
				forward,
				adjoint,
				qubits,
			}
		})
	}
}
pub fn execute_matrix<K: RegisterKind>(
	MatrixDispatch { pair, states }: MatrixDispatch<'_>,
	register: &mut Register<'_, K>,
	targets: &[i32],
	inverse: bool,
) -> Result<()> {
	match pair {
		NativeMatrix::Dense {
			forward,
			adjoint,
			qubits,
		} => {
			if targets.len() != *qubits {
				return Err(Error::Value("numerical operator target count"));
			}
			let (forward, adjoint) = if inverse {
				(adjoint, forward)
			} else {
				(forward, adjoint)
			};
			quest_sys::leftapply_comp_matr(register.pin(), targets, forward)
				.context("applying numerical operator")?;
			if register.is_density() {
				quest_sys::rightapply_comp_matr(register.pin(), targets, adjoint)
					.context("applying numerical adjoint to density")?;
			}
		}
		NativeMatrix::UnitaryDense {
			forward,
			adjoint,
			target_count,
		} => {
			let target_wires = targets
				.get(..*target_count)
				.ok_or(Error::Value("unitary target count"))?;
			let control_wires = targets
				.get(*target_count..)
				.ok_or(Error::Value("unitary control count"))?;
			if control_wires.len() != states.len() {
				return Err(Error::Value("unitary signed control count"));
			}
			for (index, &wire) in targets.iter().enumerate() {
				register.check_qubit(usize::try_from(wire).map_err(|_| Error::Overflow)?)?;
				if targets.get(..index).ok_or(Error::Overflow)?.contains(&wire) {
					return Err(Error::Value("unitary controls and targets overlap"));
				}
			}
			crate::native_admission::admit_dense_partition(
				register.deployment().local_amplitudes(),
				*target_count,
			)?;
			let matrix = if inverse { adjoint } else { forward };
			if states.is_empty() {
				quest_sys::apply_comp_matr(register.pin(), target_wires, matrix)
			} else {
				quest_sys::apply_multi_state_controlled_comp_matr(
					register.pin(),
					control_wires,
					states,
					target_wires,
					matrix,
				)
			}
			.context("applying individually admitted controlled unitary")?;
		}
		NativeMatrix::Diagonal {
			forward,
			adjoint,
			qubits,
		} => {
			if targets.len() != *qubits {
				return Err(Error::Value("diagonal operator target count"));
			}
			let (forward, adjoint) = if inverse {
				(adjoint, forward)
			} else {
				(forward, adjoint)
			};
			quest_sys::leftapply_diag_matr(register.pin(), targets, forward)
				.context("applying diagonal operator")?;
			if register.is_density() {
				quest_sys::rightapply_diag_matr(register.pin(), targets, adjoint)
					.context("applying diagonal adjoint to density")?;
			}
		}
	}
	Ok(())
}
pub fn reset_channel() -> Result<UniquePtr<quest_sys::KrausMap>> {
	let zero = quest_sys::QuestComplex { re: 0., im: 0. };
	let one = quest_sys::QuestComplex { re: 1., im: 0. };
	let mut map = quest_sys::create_kraus_map(1, 2).context("allocating density reset channel")?;
	quest_sys::set_kraus_map_flat(
		map.pin_mut(),
		&[one, zero, zero, zero, zero, one, zero, zero],
		2,
		2,
	)
	.context("preparing reset channel")?;
	Ok(map)
}
#[cfg(feature = "qsvt")]
pub fn native_matrix<T: faer::traits::Conjugate<Canonical = Complex64>>(
	view: faer::MatRef<'_, T>,
) -> Result<UniquePtr<quest_sys::CompMatr>> {
	let values = crate::register::pack_matrix(view)?;
	upload_dense(
		&values,
		i32::try_from(view.nrows().ilog2()).map_err(|_| Error::Overflow)?,
		i64::try_from(view.nrows()).map_err(|_| Error::Overflow)?,
	)
}
fn upload_dense(
	values: &[quest_sys::QuestComplex],
	width: i32,
	dimension: i64,
) -> Result<UniquePtr<quest_sys::CompMatr>> {
	let mut native = quest_sys::create_comp_matr(width).context("allocating native matrix")?;
	quest_sys::set_comp_matr_flat(native.pin_mut(), values, dimension)
		.context("transferring row-major matrix")?;
	Ok(native)
}
#[cfg(any(feature = "qsvt", all(feature = "mpi", quest_native_mpi)))]
fn execute<K: RegisterKind>(
	op: &PreparedOp,
	register: &mut Register<'_, K>,
	bits: &mut [bool],
	pools: &mut Pools,
) -> Result<()> {
	match op {
		PreparedOp::Oracle {
			body,
			targets,
			controls,
			adjoint,
		} => pools.run_oracle(*body, targets, controls, *adjoint, register),
		PreparedOp::Numerical { variant, targets } => {
			execute_matrix(pools.matrix(*variant)?, register, targets, false)
		}
		PreparedOp::Channel { channel, targets } => {
			quest_sys::mix_kraus_map(register.pin(), targets, pools.channel(*channel)?)
				.context("applying density channel")
		}
		PreparedOp::Reset { target, map } => {
			if register.is_density() {
				quest_sys::mix_kraus_map(
					register.pin(),
					&[i32::try_from(*target).map_err(|_| Error::Overflow)?],
					pools.reset(*map)?,
				)
				.context("resetting density qubit")
			} else {
				if register.measure(*target)? == Outcome::One {
					register.x(*target)?;
				}
				Ok(())
			}
		}
		PreparedOp::Conditional {
			bit,
			expected,
			operation,
		} => {
			if *bits.get(*bit).ok_or(Error::Value("invalid prepared bit"))? == *expected {
				execute(operation, register, bits, pools)?;
			}
			Ok(())
		}
		PreparedOp::Gate(gate) => gate.execute(register),
		PreparedOp::Measure { qubit, bit } => {
			*bits
				.get_mut(*bit)
				.ok_or(Error::Value("invalid prepared bit"))? = register.measure(*qubit)?.as_bool();
			Ok(())
		}
		PreparedOp::Barrier => Ok(()),
	}
}

#[cfg(all(test, any(feature = "qsvt", all(feature = "mpi", quest_native_mpi))))]
mod walk_tests {
	use super::*;
	use crate::preparation::{
		Requests,
		ledger_tests::{self, Request, ReturnedIds, fail},
	};
	use googletest::prelude::*;
	use quest_compile::{MatrixPolicy, NumericalOperator, QuantumRegionBuilder};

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
