//! Owned keys for charging one definition across overlapping publications.
//! Keep every address-based key pinned and the verified owner inaccessible.
mod origin;
use super::{Arc, FiniteHistory, RetainedStorage, SnapshotId, VerifiedRoutineProgram};
use crate::routine::finite::call::BoundArgument;
use crate::{Angle, QuantumPayload, classical::ScalarValue, routine::link::Files, ssa::Captures};
use std::collections::BTreeMap;
use std::{cmp::Ordering, fmt};

#[derive(Clone)]
enum Allocation {
	Expressions(Arc<[Angle]>),
	Arguments(Arc<[BoundArgument]>),
	Targets(Arc<[crate::quantum::QubitId]>),
	Controls(Arc<[crate::quantum::Control]>),
	Angles(Arc<[Option<crate::BoundAngleTarget>]>),
	FileName(Arc<str>),
	Evidence(Arc<crate::quantum::evidence::CompilationEvidence>),
	Symbolic(Arc<crate::angle::SymbolicAngle>),
	Negative(Arc<crate::angle::AngleExpr>),
	Signs(Arc<[bool]>),
	Operators(Arc<[crate::NumericalOperator]>),
	Origin(Arc<crate::quantum::BoundRegion>),
	Provenance(Arc<crate::quantum::ProvenanceGraph>),
	Scalars(Arc<[ScalarValue]>),
	Exact(Arc<BTreeMap<usize, Angle>>),
	Quantum(Arc<BTreeMap<usize, QuantumPayload>>),
	#[cfg(feature = "templates")]
	Syntax(crate::semantic::template::SyntaxStorage),
	#[cfg(feature = "templates")]
	Source(SnapshotId),
	Publication(VerifiedRoutineProgram),
	History(Arc<FiniteHistory>),
	Files(Arc<Files>),
	Lineage(SnapshotId),
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Identity {
	Expressions(usize),
	Arguments(usize),
	Targets(usize),
	Controls(usize),
	Angles(usize),
	FileName(usize),
	Evidence(usize),
	Symbolic(usize),
	Negative(usize),
	Signs(usize),
	Operators(usize),
	Origin(usize),
	Provenance(usize),
	Scalars(usize),
	Exact(usize),
	Quantum(usize),
	#[cfg(feature = "templates")]
	Syntax(usize),
	#[cfg(feature = "templates")]
	Source(SnapshotId),
	Publication(SnapshotId),
	History(usize),
	Files(usize),
	Lineage(SnapshotId),
}

#[derive(Clone)]
pub struct DefinitionStorage(Allocation, usize);

impl DefinitionStorage {
	pub(crate) fn actuals(
		targets: &Arc<[crate::quantum::QubitId]>,
		controls: &Arc<[crate::quantum::Control]>,
		angles: &Arc<[Angle]>,
		arguments: &Arc<[BoundArgument]>,
		coefficients: usize,
	) -> super::Result<[Self; 4]> {
		fn size<T>(slice: &[T]) -> super::Result<usize> {
			size_of_val(slice)
				.checked_add(size_of::<[usize; 2]>())
				.ok_or(super::Error::StorageLimit)
		}
		Ok([
			Self(Allocation::Targets(targets.clone()), size(targets)?),
			Self(Allocation::Controls(controls.clone()), size(controls)?),
			Self(Allocation::Expressions(angles.clone()), size(angles)?),
			Self(
				Allocation::Arguments(arguments.clone()),
				size(arguments)?
					.checked_add(coefficients)
					.ok_or(super::Error::StorageLimit)?,
			),
		])
	}

	pub(super) fn angle(angle: &Angle) -> super::Result<Option<Self>> {
		use crate::angle::AngleExpr;
		let allocation = match angle.expression() {
			AngleExpr::Symbolic(source) => Allocation::Symbolic(source.clone()),
			AngleExpr::Negative(inner) => Allocation::Negative(inner.clone()),
			AngleExpr::Opaque(_) => return Ok(None),
		};
		Ok(Some(Self(allocation, angle.retained_bytes()?)))
	}

	pub(super) fn payload(payload: &QuantumPayload) -> super::Result<Self> {
		let (_, bytes) = payload
			.capture_storage()
			.map_err(|_| super::Error::StorageLimit)?;
		let allocation = match payload {
			QuantumPayload::Matrix { control_states, .. } => {
				Allocation::Signs(control_states.clone())
			}
			QuantumPayload::Channel(channel) => Allocation::Operators(channel.operator_storage()),
		};
		Ok(Self(allocation, bytes))
	}

	pub(super) fn captures(bank: &Captures, non_matrix: usize) -> super::Result<[Self; 3]> {
		let scalars = bank
			.scalar_storage()
			.map_err(|_| super::Error::StorageLimit)?;
		let quantum = bank
			.quantum_index_storage()
			.map_err(|_| super::Error::StorageLimit)?;
		// Matrix, control, operator and angle allocations already have
		// their own keys, leaving just the three collection charges.
		let exact = non_matrix
			.checked_sub(scalars)
			.and_then(|n| n.checked_sub(quantum))
			.ok_or(super::Error::StorageLimit)?;
		Ok([
			Self(Allocation::Scalars(bank.scalars.clone()), scalars),
			Self(Allocation::Exact(bank.exact.clone()), exact),
			Self(Allocation::Quantum(bank.quantum.clone()), quantum),
		])
	}

	#[cfg(feature = "templates")]
	pub(super) const fn source(id: SnapshotId, bytes: usize) -> Self {
		Self(Allocation::Source(id), bytes)
	}

	#[cfg(feature = "templates")]
	pub(super) const fn syntax(
		syntax: crate::semantic::template::SyntaxStorage,
		bytes: usize,
	) -> Self {
		Self(Allocation::Syntax(syntax), bytes)
	}

	fn identity(&self) -> Identity {
		match &self.0 {
			Allocation::Expressions(values) => Identity::Expressions(Arc::as_ptr(values).addr()),
			Allocation::Arguments(values) => Identity::Arguments(Arc::as_ptr(values).addr()),
			Allocation::Targets(values) => Identity::Targets(Arc::as_ptr(values).addr()),
			Allocation::Controls(values) => Identity::Controls(Arc::as_ptr(values).addr()),
			Allocation::Angles(values) => Identity::Angles(Arc::as_ptr(values).addr()),
			Allocation::FileName(values) => Identity::FileName(Arc::as_ptr(values).addr()),
			Allocation::Evidence(values) => Identity::Evidence(Arc::as_ptr(values).addr()),
			Allocation::Symbolic(values) => Identity::Symbolic(Arc::as_ptr(values).addr()),
			Allocation::Negative(values) => Identity::Negative(Arc::as_ptr(values).addr()),
			Allocation::Signs(values) => Identity::Signs(Arc::as_ptr(values).addr()),
			Allocation::Operators(values) => Identity::Operators(Arc::as_ptr(values).addr()),
			Allocation::Provenance(graph) => Identity::Provenance(Arc::as_ptr(graph).addr()),
			Allocation::Origin(region) => Identity::Origin(Arc::as_ptr(region).addr()),
			Allocation::Scalars(values) => Identity::Scalars(Arc::as_ptr(values).addr()),
			Allocation::Exact(values) => Identity::Exact(Arc::as_ptr(values).addr()),
			Allocation::Quantum(values) => Identity::Quantum(Arc::as_ptr(values).addr()),
			#[cfg(feature = "templates")]
			Allocation::Syntax(syntax) => Identity::Syntax(syntax.identity()),
			#[cfg(feature = "templates")]
			Allocation::Source(id) => Identity::Source(*id),
			Allocation::Publication(owner) => Identity::Publication(owner.snapshot()),
			Allocation::History(history) => Identity::History(Arc::as_ptr(history).addr()),
			Allocation::Files(files) => Identity::Files(Arc::as_ptr(files).addr()),
			Allocation::Lineage(id) => Identity::Lineage(*id),
		}
	}

	#[must_use]
	pub const fn bytes(&self) -> usize {
		self.1
	}
}

impl fmt::Debug for DefinitionStorage {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("DefinitionStorage")
			.field("bytes", &self.1)
			.finish_non_exhaustive()
	}
}
impl PartialEq for DefinitionStorage {
	fn eq(&self, other: &Self) -> bool {
		self.identity() == other.identity()
	}
}
impl Eq for DefinitionStorage {}
impl PartialOrd for DefinitionStorage {
	fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
		Some(self.cmp(other))
	}
}
impl Ord for DefinitionStorage {
	fn cmp(&self, other: &Self) -> Ordering {
		self.identity().cmp(&other.identity())
	}
}

impl RetainedStorage {
	#[doc(hidden)]
	#[must_use]
	pub const fn definition_count(&self) -> usize {
		self.publications
			.len()
			.saturating_add(self.histories.len())
			.saturating_add(self.files.len())
			.saturating_add(self.lineages.len())
			.saturating_add(self.shared.len())
	}

	#[doc(hidden)]
	pub fn definitions(&self) -> impl Iterator<Item = DefinitionStorage> {
		let owners = self.publications.values().map(|(owner, bytes)| {
			DefinitionStorage(Allocation::Publication(owner.clone()), *bytes)
		});
		let histories = self.histories.values().map(|(history, bytes)| {
			DefinitionStorage(Allocation::History(history.clone()), *bytes)
		});
		let files = self.files.values().map(|files| {
			DefinitionStorage(Allocation::Files(files.clone()), files.retained_bytes())
		});
		let lineages = self
			.lineages
			.iter()
			.map(|(&id, &bytes)| DefinitionStorage(Allocation::Lineage(id), bytes));
		owners
			.chain(histories)
			.chain(files)
			.chain(lineages)
			.chain(self.shared.iter().cloned())
	}
}
