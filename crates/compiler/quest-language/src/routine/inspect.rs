//! Borrowed coherent definitions for compiler and QSVT consumers.
//! These views cannot issue handles, select a stronger kind or expose a
//! verified owner. The lifetime ties every lookup to one publication.
use super::{Callee, Coherent, Entry, Invocation, Routine};
use crate::{
	NumericalOperator, QuantumPayload,
	ssa::{
		CoherentBody, RoutineBody, RoutineId, RoutineKind, Slot, SlotId, SnapshotId,
		VerifiedRoutineProgram,
	},
};

#[derive(Clone, Copy)]
pub struct RoutineDefinition<'a> {
	owner: &'a VerifiedRoutineProgram,
	id: RoutineId,
	kind: RoutineKind,
	body: &'a CoherentBody,
	parameters: &'a [SlotId],
	frames: usize,
}

#[must_use]
pub fn routine<K: Coherent>(handle: &Routine<K>) -> RoutineDefinition<'_> {
	RoutineDefinition::entry(&handle.entry, K::KIND)
}

#[must_use]
pub fn invocation(call: &Invocation) -> RoutineDefinition<'_> {
	match call.handle() {
		Callee::Unitary(handle) => routine(handle),
		Callee::Numerical(handle) => routine(handle),
	}
}

impl<'a> RoutineDefinition<'a> {
	#[expect(
		clippy::expect_used,
		reason = "Routine::from_verified checks this private entry against its immutable owner and Coherent excludes control flow"
	)]
	fn entry(entry: &'a Entry, kind: RoutineKind) -> Self {
		let mut view = Self::select(&entry.owner, entry.id)
			.expect("a verified coherent entry retains its body and frame proof");
		view.kind = kind;
		view
	}

	fn select(owner: &'a VerifiedRoutineProgram, id: RoutineId) -> Option<Self> {
		let row = owner.program().routine(id)?;
		let RoutineBody::Coherent(body) = &row.body else {
			return None;
		};
		Some(Self {
			owner,
			id,
			kind: row.kind,
			body,
			parameters: &row.parameters,
			frames: owner.call_frames(id)?,
		})
	}

	#[must_use]
	pub fn identity(self) -> (SnapshotId, RoutineId) {
		(self.owner.snapshot(), self.id)
	}
	#[must_use]
	pub const fn kind(self) -> RoutineKind {
		self.kind
	}
	#[must_use]
	pub const fn body(self) -> &'a CoherentBody {
		self.body
	}
	#[must_use]
	pub const fn parameters(self) -> &'a [SlotId] {
		self.parameters
	}
	#[must_use]
	pub fn slot(self, id: SlotId) -> Option<&'a Slot<RoutineId>> {
		self.owner
			.program()
			.slots
			.get(id.index())
			.filter(|slot| slot.id == id && slot.region == self.id)
	}
	#[must_use]
	pub const fn call_frames(self) -> usize {
		self.frames
	}
	#[must_use]
	pub fn child(self, id: RoutineId) -> Option<Self> {
		if !self
			.body
			.instructions
			.iter()
			.flat_map(|item| item.operation.bindings())
			.any(|binding| binding.routine == id)
		{
			return None;
		}
		Self::select(self.owner, id)
	}
	#[must_use]
	pub fn matrix(self, key: usize) -> Option<&'a NumericalOperator> {
		let QuantumPayload::Matrix { matrix, .. } = self.owner.captures().quantum.get(&key)? else {
			return None;
		};
		Some(matrix)
	}
}
