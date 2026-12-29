//! Shared handles to checked definitions. Only independently verified
//! snapshots can supply a program entry and its captured values.

mod compose;
#[cfg(test)]
mod compose_tests;
mod definition;
pub(crate) mod finite;
pub(crate) mod link;
#[cfg(test)]
mod link_tests;

pub use finite::{
	FiniteHistory,
	call::{BoundInvocation, Invocation},
};
#[doc(hidden)]
pub mod inspect;

use crate::{
	diagnostic::ResourceKind,
	quantum::ControlState,
	semantic::{CompileLimits, ErrorKind, SemanticError, retained::sum},
	ssa::{RepeatCount, RoutineBody, RoutineId, RoutineKind, Type, VerifiedRoutineProgram},
};
use std::{marker::PhantomData, sync::Arc};

/// Exact gates and calls, with an exact inverse.
#[derive(Debug, Clone, Copy)]
pub struct Unitary;

/// Coherent work with per-matrix numerical admission.
#[derive(Debug, Clone, Copy)]
pub struct Numerical;

/// General procedure calls, including measurements and control flow.
#[derive(Debug, Clone, Copy)]
pub struct Effectful;

mod sealed {
	pub trait Sealed {}
	impl Sealed for super::Unitary {}
	impl Sealed for super::Numerical {}
	impl Sealed for super::Effectful {}
}

/// The capability retained by a handle.
pub trait Kind: sealed::Sealed + Copy {
	const KIND: RoutineKind;
}

impl Kind for Unitary {
	const KIND: RoutineKind = RoutineKind::Unitary;
}
impl Kind for Numerical {
	const KIND: RoutineKind = RoutineKind::Numerical;
}
impl Kind for Effectful {
	const KIND: RoutineKind = RoutineKind::Effectful;
}

/// Kinds which support a coherent call and its adjoint.
pub trait Coherent: Kind {
	/// The weaker capability of the two arms of a select.
	type SelectedWith<One: Coherent>: Coherent;
}

impl Coherent for Unitary {
	type SelectedWith<One: Coherent> = One;
}

impl Coherent for Numerical {
	type SelectedWith<One: Coherent> = Self;
}

/// A coherent handle with the capability chosen by this caller.
#[derive(Debug, Clone)]
pub(crate) enum Callee {
	Unitary(Routine<Unitary>),
	Numerical(Routine<Numerical>),
}

/// An immutable view of a routine. Cloning the handle shares its definition.
///
/// A numerical adjoint carries no exact inverse law. An effectful routine
/// supports neither adjoint nor inverse, even after a zero repetition.
///
/// ```compile_fail,E0599
/// use quest_language::{Routine, Numerical};
/// fn inverse(handle: Routine<Numerical>) { let _ = handle.inverse(); }
/// ```
/// ```compile_fail,E0599
/// use quest_language::{Routine, Effectful};
/// fn reverse(handle: Routine<Effectful>) { let _ = handle.adjoint(); }
/// ```
/// ```compile_fail,E0599
/// use quest_language::{Routine, Effectful};
/// fn inverse(handle: Routine<Effectful>) { let _ = handle.inverse(); }
/// ```
///
/// A wrapper that weakens a handle also loses signed powers.
///
/// ```compile_fail,E0599
/// use quest_language::{Numerical, Routine, Unitary};
/// fn through_wrapper(handle: Routine<Unitary>) {
///     let weakened: Routine<Numerical> = handle.into();
///     let _ = weakened.pow(-1);
/// }
/// ```
///
/// Use `From` to give up capabilities. A conversion cannot recover them.
///
/// ```compile_fail,E0277
/// use quest_language::{Routine, Numerical, Unitary};
/// fn strengthen(handle: Routine<Numerical>) -> Routine<Unitary> { handle.into() }
/// ```
/// ```compile_fail,E0277
/// use quest_language::{Routine, Numerical, Effectful};
/// fn strengthen(handle: Routine<Effectful>) -> Routine<Numerical> { handle.into() }
/// ```
#[derive(Debug, Clone)]
pub struct Routine<K: Kind> {
	entry: Entry,
	kind: PhantomData<K>,
}

#[derive(Debug, Clone)]
struct Entry {
	owner: VerifiedRoutineProgram,
	id: RoutineId,
	width: usize,
	angles: usize,
	history: Option<Arc<FiniteHistory>>,
	lineage: Option<Arc<link::Lineage>>,
	returns_value: bool,
	controls: Option<Arc<[ControlState]>>,
	adjoint: bool,
	repeat: RepeatCount,
}

impl Entry {
	fn reserve(
		&self,
		storage: &mut crate::quantum::RetainedStorage,
		max_matrix_bytes: usize,
		mut limits: CompileLimits,
	) -> crate::quantum::Result<(usize, CompileLimits)> {
		let bytes =
			storage.measure_with_limit(max_matrix_bytes, |walk| self.measure(walk, &mut limits))?;
		Ok((bytes, limits))
	}

	fn measure(
		&self,
		walk: &mut crate::quantum::StagedStorage<'_>,
		limits: &mut CompileLimits,
	) -> crate::quantum::Result<usize> {
		let lineage = self.lineage.as_deref();
		let histories = self
			.history
			.iter()
			.chain(lineage.into_iter().flat_map(link::Lineage::histories));
		walk.definition(&self.owner, limits, lineage, histories)
	}
}

impl<K: Coherent> From<Routine<K>> for Callee {
	fn from(handle: Routine<K>) -> Self {
		// The kind belongs to the view. Its owner may still have a
		// stronger definition after a caller has weakened the handle.
		if K::KIND == RoutineKind::Unitary {
			Self::Unitary(Routine {
				entry: handle.entry,
				kind: PhantomData,
			})
		} else {
			Self::Numerical(Routine {
				entry: handle.entry,
				kind: PhantomData,
			})
		}
	}
}

#[cfg_attr(
	all(not(test), not(feature = "templates")),
	expect(dead_code, reason = "source imports await linkage")
)]
impl Callee {
	pub(crate) fn reserve(
		&self,
		storage: &mut crate::quantum::RetainedStorage,
		limits: CompileLimits,
	) -> Result<CompileLimits, SemanticError> {
		match self {
			Self::Unitary(handle) => handle.reserve_import(storage, limits),
			Self::Numerical(handle) => handle.reserve_import(storage, limits),
		}
	}
}

impl<K: Kind> Routine<K> {
	pub(crate) fn reserve_import(
		&self,
		storage: &mut crate::quantum::RetainedStorage,
		mut limits: CompileLimits,
	) -> Result<CompileLimits, SemanticError> {
		let entry = &self.entry;
		if let Some(signs) = &entry.controls {
			let bytes = sum([size_of_val(signs.as_ref()), size_of::<[usize; 2]>()])?;
			limits.storage_bytes = limits
				.storage_bytes
				.checked_sub(bytes)
				.ok_or_else(|| SemanticError::budget("routine handle controls"))?;
		}
		entry
			.reserve(storage, usize::MAX, limits)
			.map(|(_, remaining)| remaining)
			.map_err(|_| SemanticError::budget("captured routine exceeds template limits"))
	}
}

impl<K: Kind> Routine<K> {
	/// Select a checked definition, retaining the snapshot and its captures.
	/// # Errors
	/// Rejects a foreign or missing ID, a main program with its own I/O and
	/// allocations, or a stronger kind than was verified.
	pub fn from_verified(
		owner: &VerifiedRoutineProgram,
		id: RoutineId,
	) -> Result<Self, SemanticError> {
		let program = owner.program();
		let row = program
			.routine(id)
			.ok_or_else(|| SemanticError::invalid("unknown or foreign routine"))?;
		if program.entry == id && matches!(row.body, RoutineBody::ControlFlow { .. }) {
			return Err(SemanticError::new(
				ErrorKind::Type,
				"the main program cannot be called",
			));
		}
		if row.kind != K::KIND
			&& row.kind != RoutineKind::Unitary
			&& K::KIND != RoutineKind::Effectful
		{
			return Err(SemanticError::new(
				ErrorKind::Type,
				"routine kind is too weak",
			));
		}
		let (width, angles) = row
			.parameters
			.iter()
			.try_fold((0, 0), |(total, angles), slot| {
				match program.slots.get(slot.index()).map(|slot| &slot.ty) {
					Some(Type::Qubit(width)) => Ok((sum([total, *width])?, angles)),
					Some(_) => Ok((total, sum([angles, 1])?)),
					None => Err(SemanticError::invalid("missing routine parameter")),
				}
			})?;
		Ok(Self {
			entry: Entry {
				owner: owner.clone(),
				id,
				width,
				angles,
				history: None,
				lineage: None,
				returns_value: row.result != Type::Void,
				controls: None,
				adjoint: false,
				repeat: RepeatCount::ONE,
			},
			kind: PhantomData,
		})
	}

	/// Source occurrences and mandatory order for a directly imported finite definition.
	#[must_use]
	pub fn finite_history(&self) -> Option<&FiniteHistory> {
		self.entry.history.as_deref()
	}

	/// Quantum width including the controls on this view.
	#[must_use]
	pub const fn num_qubits(&self) -> usize {
		self.entry.width
	}

	#[must_use]
	pub const fn repetitions(&self) -> usize {
		self.entry.repeat.get()
	}

	/// Repeat without copying any body or argument.
	/// # Errors
	/// Rejects overflow and zero invocations of a procedure with a result.
	pub fn repeat(&self, count: usize) -> Result<Self, SemanticError> {
		if count == 0 && self.entry.returns_value {
			return Err(SemanticError::new(
				ErrorKind::Type,
				"a procedure result requires at least one invocation",
			));
		}
		let mut view = self.clone();
		view.entry.repeat = self.entry.repeat.checked_mul(count)?;
		Ok(view)
	}

	/// Identity compares definitions. It says nothing about their arguments or modifiers.
	#[must_use]
	pub fn same_entry<T: Kind>(&self, other: &Routine<T>) -> bool {
		self.entry.id == other.entry.id
			&& self.entry.owner.snapshot() == other.entry.owner.snapshot()
	}
}

impl Routine<Effectful> {
	/// The signature follows the original parameter order. A weakened
	/// coherent view adds its control wires after those parameters.
	pub(crate) fn check_signature<T: std::borrow::Borrow<Type>>(
		&self,
		parameters: impl ExactSizeIterator<Item = Result<(T, bool, bool), SemanticError>>,
		result: &Type,
	) -> Result<(), SemanticError> {
		let program = self.entry.owner.program();
		let row = program
			.routine(self.entry.id)
			.ok_or_else(|| SemanticError::invalid("missing imported procedure"))?;
		let controls = self.entry.controls.as_deref().unwrap_or_default();
		if parameters.len() != sum([row.parameters.len(), controls.len()])? {
			return Err(SemanticError::new(
				ErrorKind::Type,
				"procedure parameter count mismatch",
			));
		}
		if result != &row.result {
			return Err(SemanticError::new(
				ErrorKind::Type,
				"procedure result type or shape mismatch",
			));
		}
		for (index, param) in parameters.enumerate() {
			let (ty, reference, mutable) = param?;
			let (expected, by_ref, writable) = if let Some(id) = row.parameters.get(index) {
				let slot = program
					.slots
					.get(id.index())
					.ok_or_else(|| SemanticError::invalid("missing procedure parameter"))?;
				(&slot.ty, slot.reference, slot.mutable)
			} else {
				(&Type::Qubit(1), true, true)
			};
			// A local copy of a value may be writable without requiring
			// write access to the argument in the caller.
			if ty.borrow() != expected || by_ref != reference || (reference && mutable != writable)
			{
				return Err(SemanticError::new(
					ErrorKind::Type,
					format!("procedure parameter {index} has the wrong type or passing mode"),
				));
			}
		}
		Ok(())
	}
}

impl From<Routine<Unitary>> for Routine<Numerical> {
	fn from(source: Routine<Unitary>) -> Self {
		Self {
			entry: source.entry,
			kind: PhantomData,
		}
	}
}

impl From<Routine<Unitary>> for Routine<Effectful> {
	fn from(source: Routine<Unitary>) -> Self {
		Self {
			entry: source.entry,
			kind: PhantomData,
		}
	}
}

impl From<Routine<Numerical>> for Routine<Effectful> {
	fn from(source: Routine<Numerical>) -> Self {
		Self {
			entry: source.entry,
			kind: PhantomData,
		}
	}
}

impl<K: Coherent> Routine<K> {
	#[must_use]
	pub const fn num_angles(&self) -> usize {
		self.entry.angles
	}

	#[must_use]
	pub const fn is_adjoint(&self) -> bool {
		self.entry.adjoint
	}

	/// Reverse the direction of this invocation, including its global phase.
	#[must_use]
	pub fn adjoint(&self) -> Self {
		let mut view = self.clone();
		view.entry.adjoint = !view.entry.adjoint;
		view
	}

	/// Ordered signs of the extra control wires at the end of this interface.
	#[must_use]
	pub fn controls(&self) -> &[ControlState] {
		self.entry.controls.as_deref().unwrap_or_default()
	}

	/// Add outer controls before the existing control suffix.
	/// # Errors
	/// Rejects width overflow or insufficient wire and storage allowances.
	pub fn controlled(
		&self,
		signs: &[ControlState],
		limits: CompileLimits,
	) -> Result<Self, SemanticError> {
		let width = sum([self.num_qubits(), signs.len()])?;
		check(ResourceKind::Qubits, width, limits.qubits)?;
		let mut view = self.clone();
		if !signs.is_empty() {
			let count = sum([signs.len(), self.controls().len()])?;
			let bytes = bytes::<ControlState>(count)?;
			// Reserve the temporary vector, the Arc payload and its header together.
			check(
				ResourceKind::StorageBytes,
				sum([bytes, bytes, size_of::<[usize; 2]>()])?,
				limits.storage_bytes,
			)?;
			let mut controls = Vec::with_capacity(count);
			controls.extend_from_slice(signs);
			controls.extend_from_slice(self.controls());
			view.entry.width = width;
			view.entry.controls = Some(controls.into());
		}
		Ok(view)
	}
}

impl Routine<Unitary> {
	#[must_use]
	pub fn inverse(&self) -> Self {
		self.adjoint()
	}

	/// Apply a signed power. A negative exponent uses the exact inverse.
	/// # Errors
	/// Rejects overflow with earlier repetitions.
	pub fn pow(&self, exponent: isize) -> Result<Self, SemanticError> {
		let mut view = self.repeat(exponent.unsigned_abs())?;
		view.entry.adjoint ^= exponent.is_negative();
		Ok(view)
	}
}

fn check(resource: ResourceKind, demand: usize, limit: usize) -> Result<(), SemanticError> {
	if demand > limit {
		return Err(SemanticError::limit(
			resource,
			demand,
			limit,
			"routine construction limit exceeded",
		));
	}
	Ok(())
}

fn bytes<T>(count: usize) -> Result<usize, SemanticError> {
	count
		.checked_mul(size_of::<T>())
		.ok_or_else(|| SemanticError::budget("routine storage overflow"))
}
