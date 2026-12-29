//! Composite and collective region owners.
use super::Schedule;
use crate::{
	QubitCount, Result,
	environment::Reservation,
	preparation::{
		NumericalRunToken, NumericalStamp, Pools, PreparationInputs, RegisterShape, Requests,
	},
	register::{Register, RegisterKind},
};
use quest_compile::RegionPlan;

/// Native resources prepared transactionally. A failed run leaves the register
/// indeterminate and reports the failing instruction and per-qubit progress.
pub struct PreparedRegion<'env> {
	pools: Pools,
	schedule: Schedule,
	stamp: NumericalStamp<'env>,
	_reservation: Reservation<'env>,
	_plan: RegionPlan,
}
impl crate::environment::RuntimeResources {
	/// Preparation admission: walk the plan once into ledger requests, building each
	/// prepared op with its ids in place, then reserve what the ledger admitted.
	/// `inputs` is the caller's one native read; nothing native is allocated here.
	#[cfg(any(test, feature = "qsvt"))]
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
		requests.fixed(plan.provenance().retained_bytes()?)?;
		let schedule = Schedule::request(&mut requests, plan.instructions(), plan.num_bits())?;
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
			schedule,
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
	schedule: Schedule,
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
			schedule: self.schedule,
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
		register.run_admitted(|register| self.schedule.execute(register, &mut self.pools).map(drop))
	}
}
