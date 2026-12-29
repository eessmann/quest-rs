//! Reuse the compiler's selected source mapping and reserve only the
//! physical interface needed after deterministic control-flow admission.
use super::{Physical, Products, Selected, Visit, Wires, invalid, refusal};
use crate::{StructuredOccurrence, TargetSnapshotId};
use quest_language::vm::{
	InterpreterLimits, MatrixRequest, QuantumBackend, RuntimeCause, RuntimeError,
	direct::prepared::{AdmissionEvent, Closed, PreparedDispatch},
};
use std::{convert::Infallible, ops::ControlFlow};

pub(in super::super) struct ClosedSelection<M, H> {
	target: TargetSnapshotId,
	dispatch: PreparedDispatch<Closed<M>>,
	products: Option<Products<H>>,
	retained: usize,
	peak: usize,
}

impl<M, H> ClosedSelection<M, H> {
	pub(in super::super) const fn dispatch(&self) -> &PreparedDispatch<Closed<M>> {
		&self.dispatch
	}

	pub(in super::super) const fn retained_bytes(&self) -> usize {
		self.retained
	}

	pub(in super::super) const fn peak_bytes(&self) -> usize {
		self.peak
	}

	fn check<E>(&self, selected: &Selected) -> Result<(), RuntimeError<E>> {
		// Distinct targets can share the same unedited dispatch.
		if self.target != selected.checked.id() {
			return Err(refusal(invalid()));
		}
		Ok(())
	}
}

fn active<M: Copy>(
	dispatch: &PreparedDispatch<Closed<M>>,
	inputs: &[StructuredOccurrence],
) -> bool {
	// The checked window witness makes its inputs execute together.
	inputs
		.first()
		.is_some_and(|site| dispatch.active(site.block, site.instruction))
}

impl Selected {
	/// The caller has already charged the snapshot, dispatch and selected
	/// target. The returned charges cover only this additional owner.
	/// Observe source bindings before active profiles. A break ends the
	/// stream while admission continues to the first source failure.
	pub(in super::super) fn close<B, M, H>(
		&self,
		limits: InterpreterLimits,
		allowance: usize,
		matrix: Option<M>,
		handler: Option<H>,
		observe: impl FnMut(AdmissionEvent<'_>) -> ControlFlow<()>,
	) -> Result<ClosedSelection<M, H>, RuntimeError<Infallible>>
	where
		B: QuantumBackend,
		M: Copy + Fn(&mut B, MatrixRequest<'_>) -> Result<(), B::Error>,
		H: Copy + Fn(&mut B, Visit<'_>) -> Result<(), B::Error>,
	{
		let storage = || refusal(RuntimeCause::StorageLimit);
		let header = size_of::<ClosedSelection<M, H>>()
			.checked_sub(size_of::<PreparedDispatch<Closed<M>>>())
			.ok_or_else(storage)?;
		let available = allowance.checked_sub(header).ok_or_else(storage)?;
		let owner = self.checked.execution().verified();
		let run = owner.runnable().ok_or_else(|| refusal(invalid()))?;
		let dispatch = if self.dispatch.width.is_some() {
			self.dispatch()
				.close_projected(run, limits, available, matrix, observe)?
		} else {
			self.dispatch()
				.close_observed(limits, available, matrix, observe)?
		};
		let width = self
			.checked
			.reachable_windows()
			.filter(|(_, w)| active(&dispatch, w.inputs()))
			.map(|(_, w)| w.interface().len())
			.max();
		let bytes = super::wire_bytes(width.unwrap_or(0)).ok_or_else(storage)?;
		limits
			.storage_bytes
			.checked_sub(bytes)
			.filter(|&available| dispatch.interpreter_bytes() <= available)
			.ok_or_else(storage)?;
		let retained = header
			.checked_add(dispatch.retained_bytes())
			.and_then(|n| n.checked_add(bytes))
			.filter(|&n| n <= allowance)
			.ok_or_else(storage)?;
		// The discovery queue is gone when the physical wires are reserved.
		let peak = header
			.checked_add(dispatch.peak_bytes())
			.ok_or_else(storage)?
			.max(retained);
		let products = match width {
			Some(width) => Some(Products {
				apply: handler.ok_or_else(|| {
					refusal(RuntimeCause::Unsupported("target operation handler"))
				})?,
				scratch: Wires::reserve(width)?,
			}),
			None => None,
		};
		Ok(ClosedSelection {
			target: self.checked.id(),
			dispatch,
			products,
			retained,
			peak,
		})
	}

	pub(in super::super) fn closed_physical<'a, M: Copy, H>(
		&'a self,
		closed: &'a ClosedSelection<M, H>,
	) -> Result<impl Iterator<Item = Physical<'a>> + 'a, RuntimeError<Infallible>> {
		closed.check(self)?;
		Ok(self.physical_if(move |inputs| active(&closed.dispatch, inputs)))
	}

	pub(in super::super) fn replay<B, M, H>(
		&self,
		closed: &mut ClosedSelection<M, H>,
		backend: &mut B,
	) -> Result<(), RuntimeError<B::Error>>
	where
		B: QuantumBackend,
		M: Copy + Fn(&mut B, MatrixRequest<'_>) -> Result<(), B::Error>,
		H: Copy + Fn(&mut B, Visit<'_>) -> Result<(), B::Error>,
	{
		closed.check(self)?;
		if self.dispatch.width.is_none() {
			return closed.dispatch.replay(backend);
		}
		closed.dispatch.replay_projected(
			self.dispatch(),
			backend,
			|backend, block, index, request| {
				match &mut closed.products {
					Some(products) => products.deliver(self, backend, block, index, request),
					// No physical window is active. Only unspecialized source gates remain.
					None => backend.apply_gate(request).map_err(RuntimeCause::Backend),
				}
			},
		)
	}
}
