//! Reusable dispatch recipes derived using the interpreter's own gate resolver.
use super::{
	Fault, GateRequest, OwnedGate, QuantumBackend, QuantumKind, RuntimeCause, RuntimeError,
};
use crate::{
	classical::{ScalarType, ScalarValue},
	ssa::{self, BlockId},
};
use std::sync::atomic::{AtomicU64, Ordering};

/// Process-local identity of one gate lane. Late-bound gates retain
/// identity across changes to wires, angles and direction.
///
/// Each [`prepare_dispatch`] call issues fresh IDs even for identical inputs.
/// Clones and repeated runs preserve them. Keep IDs out of persisted data
/// and agreement between ranks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DispatchId {
	publication: PublicationId,
	occurrence: Site,
	lane: usize,
}

impl DispatchId {
	pub(super) fn site(self, publication: PublicationId) -> Option<Site> {
		(self.publication == publication).then_some(self.occurrence)
	}
}

// The publication already fixes the SSA owner. Use the compact block
// index or the profile index, followed by a position within that body.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) enum Site {
	Builtin(usize, usize),
	Procedure(usize, usize),
	Coherent(usize, usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) struct PublicationId(u64);

impl PublicationId {
	pub(super) fn fresh() -> Result<Self, RuntimeError<std::convert::Infallible>> {
		static NEXT: AtomicU64 = AtomicU64::new(1);
		NEXT.try_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
			.map(Self)
			.map_err(|_| (*Fault::bare(RuntimeCause::DispatchIdExhausted)).finish())
	}

	pub(super) const fn lane(self, occurrence: Position, lane: usize) -> DispatchId {
		self.dispatch(Site::Builtin(occurrence.0.index(), occurrence.1), lane)
	}

	pub(super) const fn dispatch(self, occurrence: Site, lane: usize) -> DispatchId {
		DispatchId {
			publication: self,
			occurrence,
			lane,
		}
	}

	fn lanes(
		self,
		occurrence: Position,
		requests: &[OwnedGate],
	) -> impl ExactSizeIterator<Item = (DispatchId, &OwnedGate)> {
		// Verification ensures every value in this publication has the same SSA owner.
		requests
			.iter()
			.enumerate()
			.map(move |(lane, request)| (self.lane(occurrence, lane), request))
	}
}

pub(super) type Position = (BlockId, usize);
pub(super) type Occurrence = (Position, Vec<OwnedGate>);

/// Immutable dispatch publication tied to one verified SSA snapshot and capture set.
#[derive(Debug, Clone)]
pub struct PreparedDispatch {
	pub(super) publication: PublicationId,
	pub(super) snapshot: ssa::SnapshotId,
	pub(super) captures: Box<[ScalarValue]>,
	pub(super) requests: Vec<Occurrence>,
	pub(super) bytes: usize,
}
impl PreparedDispatch {
	pub(super) fn captures_match(&self, other: &[ScalarValue]) -> bool {
		self.captures.len() == other.len()
			&& self.captures.iter().zip(other).all(|(a, b)| {
				a.ty() == b.ty()
					&& match a.ty() {
						ScalarType::Float(_) => {
							a.to_f64().map(f64::to_bits) == b.to_f64().map(f64::to_bits)
						}
						_ => a == b,
					}
			})
	}

	pub(super) fn requests_for(
		&self,
		occurrence: Position,
	) -> Option<impl ExactSizeIterator<Item = (DispatchId, &OwnedGate)>> {
		self.requests
			.binary_search_by_key(&occurrence, |(id, _)| *id)
			.ok()
			.and_then(|index| self.requests.get(index))
			.map(|(_, requests)| self.publication.lanes(occurrence, requests))
	}

	/// Static builtin dispatches in deterministic occurrence/lane order.
	pub fn gates(&self) -> impl Iterator<Item = (DispatchId, GateRequest<'_>)> {
		self.requests
			.iter()
			.flat_map(|(occurrence, requests)| self.publication.lanes(*occurrence, requests))
			.filter_map(|(id, request)| {
				let QuantumKind::Builtin(gate) = request.kind else {
					return None;
				};
				Some((
					id,
					GateRequest {
						gate,
						parameters: &request.parameters,
						targets: &request.targets,
						controls: &request.controls,
						inverse: request.inverse,
					},
				))
			})
	}
	#[must_use]
	pub const fn occurrences(&self) -> usize {
		self.requests.len()
	}
	/// Storage charged for the publication, captures and retained gate requests.
	#[must_use]
	pub const fn retained_bytes(&self) -> usize {
		self.bytes
	}
}
#[derive(Default)]
pub(super) struct NoBackend;
impl QuantumBackend for NoBackend {
	type Error = std::convert::Infallible;
	fn apply_gate(&mut self, _: GateRequest<'_>) -> Result<(), Self::Error> {
		Ok(())
	}
	fn measure(&mut self, _: usize) -> Result<bool, Self::Error> {
		Ok(false)
	}
	fn reset(&mut self, _: usize) -> Result<(), Self::Error> {
		Ok(())
	}
	fn barrier(&mut self, _: &[usize]) -> Result<(), Self::Error> {
		Ok(())
	}
}

pub(super) fn reserve_occurrences(
	scratch: usize,
	captures: &[ScalarValue],
	limit: usize,
	candidates: usize,
) -> Result<(Vec<Occurrence>, usize), RuntimeError<std::convert::Infallible>> {
	let storage_limit = || (*Fault::bare(RuntimeCause::StorageLimit)).finish();
	let base = scratch
		.checked_add(size_of::<PreparedDispatch>())
		.and_then(|n| n.checked_add(std::mem::size_of_val(captures)))
		.filter(|&n| n <= limit)
		.ok_or_else(storage_limit)?;
	let capacity = limit
		.saturating_sub(base)
		.checked_div(size_of::<Occurrence>())
		.ok_or_else(storage_limit)?;
	let mut requests = Vec::new();
	requests
		.try_reserve_exact(candidates.min(capacity))
		.map_err(|_| (*Fault::bare(RuntimeCause::Allocation)).finish())?;
	let used = requests
		.capacity()
		.checked_mul(size_of::<Occurrence>())
		.and_then(|n| base.checked_add(n))
		.filter(|&n| n <= limit)
		.ok_or_else(storage_limit)?;
	Ok((requests, used))
}
