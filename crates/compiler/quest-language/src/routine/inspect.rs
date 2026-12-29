//! Borrowed coherent definitions for compiler and QSVT consumers.
//! These views cannot issue handles, select a stronger kind or expose a
//! verified owner. The lifetime ties every lookup to one publication.
use super::{Callee, Coherent, Entry, Invocation, Routine};
pub use crate::ssa::bindings::{Action, BindingBlock, Site, Step};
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
	pub(crate) matrix_required: bool,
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
			matrix_required: owner.coherent_matrix(id)?,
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

#[cfg(feature = "templates")]
mod digest;
#[cfg(feature = "templates")]
pub use digest::{Checked, Digest};

pub mod profile;

/// Caller arithmetic of the selected coherent definition. The source
/// ranges place nested bindings between the original scalar instructions.
pub type ScalarInstruction =
	crate::ssa::Instruction<RoutineId, crate::ssa::CallModifiers<crate::ssa::Repetition>>;

impl<'a> RoutineDefinition<'a> {
	#[must_use]
	pub fn bindings(self) -> &'a [ScalarInstruction] {
		let table = self.owner.program();
		self.body
			.bindings
			.and_then(|id| table.blocks.get(id.index()))
			.map_or(&[], |block| block.instructions.as_slice())
	}

	#[must_use]
	pub fn checkpoints(self) -> Option<&'a [BindingBlock]> {
		self.owner
			.program()
			.source
			.get(self.body.bindings?.index())?
			.as_ref()
			.map(|source| source.path.as_slice())
	}

	#[must_use]
	pub fn scalar(self, index: usize) -> Option<crate::classical::ScalarValue> {
		self.owner.captures().scalars.get(index).copied()
	}
}

impl<'a> RoutineDefinition<'a> {
	pub(crate) const fn owner(self) -> &'a VerifiedRoutineProgram {
		self.owner
	}

	/// Follow a direct edge without searching the other positions.
	#[must_use]
	pub fn child_at(self, position: usize, ordinal: usize) -> Option<Self> {
		let item = self.body.instructions.get(position)?;
		let edge = item.operation.bindings().nth(ordinal)?;
		Self::select(self.owner, edge.routine)
	}
}

/// Exercise real checked calls in dependent crates until the finite enum switch.
/// # Errors
/// Applies the finite definition, call site and parameter binding checks.
pub fn bind<K: Coherent>(
	caller: &crate::quantum::QuantumRegion,
	handle: Routine<K>,
	targets: &[crate::quantum::QubitId],
	controls: &[crate::quantum::Control],
	angles: &[crate::Angle],
	parameters: &[(crate::ParameterId, f64)],
) -> crate::quantum::Result<super::BoundInvocation> {
	let limits = caller.limits();
	let (definition, remaining) = super::finite::call::Definition::new(
		handle.into(),
		&mut crate::quantum::RetainedStorage::default(),
		limits.max_matrix_bytes,
		limits.compile,
	)?;
	let (call, _) = definition.invoke(caller.provenance(), targets, controls, angles, remaining)?;
	rebind(caller, &call, parameters)
}

/// Rebind exactly the source preserved by a finite call.
/// # Errors
/// Rejects incomplete, mismatched or nonfinite inputs and exhausted limits.
pub fn rebind(
	caller: &crate::quantum::QuantumRegion,
	call: &Invocation,
	parameters: &[(crate::ParameterId, f64)],
) -> crate::quantum::Result<super::BoundInvocation> {
	call.bind(&mut caller.bindings(parameters)?)
}

/// Count the definition once across all its live invocations. The caller
/// charges each invocation’s own arguments and operands separately.
/// # Errors
/// Rejects exhausted storage or work limits.
pub fn retain(
	call: &Invocation,
	storage: &mut crate::quantum::RetainedStorage,
	limits: crate::semantic::CompileLimits,
) -> crate::quantum::Result<(usize, crate::semantic::CompileLimits)> {
	let entry = match call.handle() {
		Callee::Unitary(handle) => &handle.entry,
		Callee::Numerical(handle) => &handle.entry,
	};
	entry.reserve(storage, usize::MAX, limits)
}

/// Charge a retained source handle, including control signs and its linked
/// publication. Reuse the walk to account for shared storage only once.
/// # Errors
/// Rejects exhausted walk, storage or matrix limits.
pub fn retain_handle<K: Coherent>(
	handle: &Routine<K>,
	storage: &mut crate::quantum::RetainedStorage,
	limits: crate::semantic::CompileLimits,
) -> Result<crate::semantic::CompileLimits, crate::semantic::SemanticError> {
	handle.reserve_import(storage, limits)
}
