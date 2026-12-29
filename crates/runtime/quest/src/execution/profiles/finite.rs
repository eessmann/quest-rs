//! Real finite sites share a replay workspace. A capture or gate ID
//! only ever addresses resources in the publication that issued it.
use super::{Constants, Operands};
use crate::{
	Error, Register, RegisterKind, Result,
	preparation::{Pools, ProfileMatrices, Requests},
	values::matrix_buffer,
};
use quest_compile::language::{
	routine::BoundInvocation,
	vm::{
		DispatchId, GateRequest, InterpreterLimits, MatrixHandler, QuantumBackend, RuntimeCause,
		RuntimeError,
		direct::prepared::{
			CheckedSite, FiniteDispatch, FiniteSite, PreparedInvocations, ProfileOperation,
			Progress,
		},
	},
};

use std::borrow::Borrow;

pub(in crate::execution) struct FiniteOperations {
	calls: PreparedInvocations,
	groups: Vec<Group>,
	operands: Operands,
}

struct Group {
	dispatch: FiniteDispatch,
	constants: Constants,
	matrices: ProfileMatrices,
}

#[expect(
	clippy::result_large_err,
	reason = "Preserve VM progress and the original backend error by value without allocating in committed replay"
)]
impl FiniteOperations {
	pub(in crate::execution) fn request(
		requests: &mut Requests<'_>,
		calls: &[impl Borrow<BoundInvocation>],
		observe: impl FnMut(ProfileOperation<'_>, Option<usize>),
	) -> Result<Self> {
		for call in calls {
			requests.routine(call.borrow())?;
		}
		let calls = PreparedInvocations::observe(
			calls.iter().map(Borrow::borrow),
			requests.remaining()?,
			observe,
		)
		.map_err(|error| match error.cause {
			RuntimeCause::StorageLimit => Error::Circuit(quest_compile::Error::StorageLimit),
			RuntimeCause::Allocation => Error::Allocation,
			RuntimeCause::DispatchIdExhausted => Error::Overflow,
			RuntimeCause::InvalidVerifiedProgram(message) => Error::Value(message),
			_ => Error::Value("invalid finite dispatch"),
		})?;
		requests.scratch(calls.scratch_bytes())?;
		requests.fixed(
			calls
				.retained_bytes()
				.checked_sub(calls.scratch_bytes())
				.ok_or(Error::Overflow)?,
		)?;
		let count = calls.dispatches().len();
		requests.fixed(
			count
				.checked_mul(size_of::<Group>())
				.ok_or(Error::Overflow)?,
		)?;
		let mut groups = matrix_buffer(count)?;
		for dispatch in calls.dispatches() {
			groups.push(Group {
				dispatch: dispatch.clone(),
				matrices: ProfileMatrices::request(requests, dispatch.matrices())?,
				constants: Constants::request(requests, dispatch.constant_actions())?,
			});
		}
		Ok(Self {
			calls,
			groups,
			operands: Operands::request(requests)?,
		})
	}

	pub(in crate::execution) fn sites(&self) -> impl ExactSizeIterator<Item = FiniteSite> {
		self.calls.sites()
	}

	pub(in crate::execution) fn prepared_routine_profiles(&self) -> usize {
		self.calls.prepared_routine_profiles()
	}

	pub(in crate::execution) fn check<'a>(
		&mut self,
		site: FiniteSite,
		progress: Progress<'a>,
		limits: InterpreterLimits,
	) -> std::result::Result<CheckedSite<'a>, RuntimeError<std::convert::Infallible>> {
		self.calls.check(site, progress, limits)
	}

	/// Restore a proved site without admitting it again. General affine
	/// recomputation may allocate bounded Dashu temporaries in the VM's
	/// charged scratch. This does not reserve physical memory. Allocator
	/// exhaustion can still abort a process, including an MPI rank.
	pub(in crate::execution) fn run_checked<K: RegisterKind>(
		&mut self,
		proof: &CheckedSite<'_>,
		register: &mut Register<'_, K>,
		pools: &Pools,
	) -> std::result::Result<usize, RuntimeError<Error>> {
		let (calls, mut backend) = self.backend(proof.site(), register, pools);
		calls.run_checked(proof, &mut backend)
	}

	pub(in crate::execution) fn run<K: RegisterKind>(
		&mut self,
		site: FiniteSite,
		progress: Progress<'_>,
		limits: InterpreterLimits,
		register: &mut Register<'_, K>,
		pools: &Pools,
	) -> std::result::Result<usize, RuntimeError<Error>> {
		let (calls, mut backend) = self.backend(site, register, pools);
		calls.run(site, progress, limits, &mut backend)
	}

	fn backend<'a, 'env, K: RegisterKind>(
		&'a mut self,
		site: FiniteSite,
		register: &'a mut Register<'env, K>,
		pools: &'a Pools,
	) -> (&'a mut PreparedInvocations, Apply<'a, 'env, K>) {
		(
			&mut self.calls,
			Apply {
				group: self.groups.get(site.publication()),
				operands: &mut self.operands,
				register,
				pools,
			},
		)
	}
}

struct Apply<'a, 'env, K: RegisterKind> {
	group: Option<&'a Group>,
	operands: &'a mut Operands,
	register: &'a mut Register<'env, K>,
	pools: &'a Pools,
}

impl<K: RegisterKind> QuantumBackend for Apply<'_, '_, K> {
	type Error = Error;
	const MATRIX: Option<MatrixHandler<Self>> = Some(|this, request| {
		let group = this
			.group
			.ok_or(Error::Value("missing routine publication"))?;
		this.operands
			.matrix(this.register, this.pools, &group.matrices, request)
	});

	fn apply_prepared_gate(&mut self, id: DispatchId, request: GateRequest<'_>) -> Result<()> {
		let group = self
			.group
			.ok_or(Error::Value("missing routine publication"))?;
		let binding = group
			.dispatch
			.binding(id)
			.ok_or(Error::Value("foreign dispatch publication"))?;
		group
			.constants
			.gate(self.operands, self.register, &binding, request)
	}

	fn apply_gate(&mut self, _: GateRequest<'_>) -> Result<()> {
		Err(Error::Value("missing prepared routine lane"))
	}
	fn measure(&mut self, _: usize) -> Result<bool> {
		Err(Error::Value("measurement in coherent routine"))
	}
	fn reset(&mut self, _: usize) -> Result<()> {
		Err(Error::Value("reset in coherent routine"))
	}
	fn barrier(&mut self, _: &[usize]) -> Result<()> {
		Err(Error::Value("barrier in coherent routine"))
	}
}

#[cfg(test)]
mod tests;
