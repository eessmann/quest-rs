//! # Design C: one shell generic over the owner's ops (built on A's internals)
//!
//! The owner hands [`admit`] a walk closure over A's `Requests` and gets back an
//! [`Admission<Ops>`], which has already done policy, the walk, pure admission, the
//! reservation and the stamp. [`Admission::materialize`] gives a [`Prepared<Ops>`], which
//! holds pools, ops, stamp and reservation. The owner's struct shrinks to
//! `Prepared<'env, MyOps>` plus what it keeps for its public API. It never names a
//! `Reservation`, a stamp or the pools separately.
use crate::a_requests::{Admitted, NumericalStamp, Pools, PreparationInputs, RegisterShape, Requests, RunToken};
use crate::domain::*;

pub struct Admission<'env, Ops> {
	ops: Ops,
	admitted: Admitted,
	stamp: NumericalStamp<'env>,
	reservation: Reservation<'env>,
}
/// Walk, admit, reserve and stamp in one call. Reserving moves inside the shell.
pub fn admit<'env, Ops>(
	resources: &'env RuntimeResources,
	inputs: &PreparationInputs,
	width: usize,
	walk: impl FnOnce(&mut Requests) -> Result<Ops>,
) -> Result<Admission<'env, Ops>> {
	let mut requests = Requests::new(inputs, width)?;
	let ops = walk(&mut requests)?;
	let admitted = requests.admit()?;
	let reservation = resources.reserve(admitted.bytes())?;
	let stamp = NumericalStamp::new(resources, width, &admitted, inputs);
	Ok(Admission {
		ops,
		admitted,
		stamp,
		reservation,
	})
}
impl<'env, Ops> Admission<'env, Ops> {
	pub fn ops(&self) -> &Ops {
		&self.ops
	}
	pub fn bytes(&self) -> usize {
		self.admitted.bytes()
	}
	pub fn materialize(self) -> Result<Prepared<'env, Ops>> {
		Ok(Prepared {
			pools: self.admitted.materialize()?,
			ops: self.ops,
			stamp: self.stamp,
			reservation: self.reservation,
		})
	}
}
pub struct Prepared<'env, Ops> {
	ops: Ops,
	pools: Pools,
	stamp: NumericalStamp<'env>,
	reservation: Reservation<'env>,
}
impl<'env, Ops> Prepared<'env, Ops> {
	pub fn environment(&self) -> &'env RuntimeResources {
		self.stamp.shape().environment()
	}
	pub fn requires_density(&self) -> bool {
		self.stamp.shape().requires_density()
	}
	pub fn retained_bytes(&self) -> usize {
		self.reservation.bytes()
	}
	pub fn pools(&self) -> &Pools {
		&self.pools
	}
	pub fn admit_run(&self, register: RegisterShape<'_>, current: &Fingerprint) -> Result<RunToken<'env>> {
		self.stamp.admit_run(register, current)
	}
	pub fn admit_environment(&self, current: &Fingerprint) -> Result<RunToken<'env>> {
		self.stamp.admit_environment(current)
	}
	/// Split borrow for the run: mutable ops, shared pools, gated by a token.
	pub fn parts(&mut self, token: &RunToken<'env>) -> (&mut Ops, &Pools) {
		debug_assert!(self.stamp.accepts(token));
		(&mut self.ops, &self.pools)
	}
}
