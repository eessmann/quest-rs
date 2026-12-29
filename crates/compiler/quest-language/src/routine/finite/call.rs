//! One retained coherent call. Its definition keeps its checked capability.
//! Only the invocation carries ordered extra controls, direction and count.
mod opaque;
use crate::{
	Angle, BoundAngleTarget, ParameterId, Routine,
	quantum::{
		Control, Error, ProvenanceGraph, QubitId, Result, RetainedStorage, program::Bindings,
	},
	routine::{Callee, Coherent, Entry, link},
	semantic::{CompileLimits, SemanticError, retained::sum},
	ssa::{
		Captures, CoherentOperation, RepeatCount, RoutineAngle, RoutineBinding, RoutineId,
		RoutineKind, RoutineProgram, SnapshotId,
	},
};
use std::{collections::BTreeMap, sync::Arc};

#[derive(Debug, Clone)]
/// One checked finite use of a coherent definition, before parameter binding.
pub struct Invocation {
	owner: u64,
	callee: Callee,
	targets: Arc<[QubitId]>,
	controls: Arc<[Control]>,
	angles: Arc<[Angle]>,
	adjoint: bool,
	repeat: RepeatCount,
}

impl Callee {
	const fn entry(&self) -> &Entry {
		match self {
			Self::Unitary(handle) => &handle.entry,
			Self::Numerical(handle) => &handle.entry,
		}
	}
}

impl PartialEq for Invocation {
	fn eq(&self, other: &Self) -> bool {
		self.owner == other.owner
			&& self.identity() == other.identity()
			&& self.kind() == other.kind()
			&& self.targets == other.targets
			&& self.controls == other.controls
			&& self.adjoint == other.adjoint
			&& self.repeat == other.repeat
			&& self.angles.len() == other.angles.len()
			&& self
				.angles
				.iter()
				.zip(other.angles.iter())
				.all(|(a, b)| a.same_source(b))
	}
}

impl Invocation {
	#[must_use]
	pub fn targets(&self) -> &[QubitId] {
		&self.targets
	}
	/// Ordered outer controls followed by the controls of the handle.
	#[must_use]
	pub fn controls(&self) -> &[Control] {
		&self.controls
	}
	/// Actual expressions in the calling region's parameter namespace.
	#[must_use]
	pub fn angles(&self) -> &[Angle] {
		&self.angles
	}
	/// The immutable definition, independent of capability and modifiers.
	#[must_use]
	pub fn identity(&self) -> (SnapshotId, RoutineId) {
		let entry = self.callee.entry();
		(entry.owner.snapshot(), entry.id)
	}
	/// The capability at this use, including any deliberate weakening.
	#[must_use]
	pub const fn kind(&self) -> RoutineKind {
		match &self.callee {
			Callee::Unitary(_) => RoutineKind::Unitary,
			Callee::Numerical(_) => RoutineKind::Numerical,
		}
	}
	#[must_use]
	pub const fn is_adjoint(&self) -> bool {
		self.adjoint
	}
	#[must_use]
	pub const fn repeat(&self) -> RepeatCount {
		self.repeat
	}
	pub(crate) fn import_key(&self) -> (SnapshotId, RoutineId, bool) {
		let (snapshot, id) = self.identity();
		(snapshot, id, self.kind() == RoutineKind::Numerical)
	}
	pub(crate) const fn callee(&self, owner: u64) -> Result<&Callee> {
		if self.owner != owner {
			return Err(Error::InvalidId);
		}
		Ok(&self.callee)
	}
	#[cfg(feature = "templates")]
	pub(in crate::routine) const fn caller(&self) -> u64 {
		self.owner
	}
	pub(in crate::routine) const fn handle(&self) -> &Callee {
		&self.callee
	}
}

#[derive(Debug, Clone)]
pub struct BoundArgument {
	radians: f64,
	target: BoundAngleTarget,
}

/// One resolved use. The original checked expressions remain available for
/// later symbolic edits, even if two distinct sources have identical targets.
#[derive(Debug, Clone)]
pub struct BoundInvocation {
	symbolic: Invocation,
	arguments: Arc<[BoundArgument]>,
}

impl PartialEq for BoundInvocation {
	fn eq(&self, other: &Self) -> bool {
		self.symbolic == other.symbolic
			&& self
				.arguments()
				.map(|(x, t)| (x.to_bits(), t))
				.eq(other.arguments().map(|(x, t)| (x.to_bits(), t)))
	}
}

impl BoundInvocation {
	/// Account for this site's shared operands, publication and entire
	/// capture bank. The caller already owns the inline invocation slot.
	/// # Errors
	/// Rejects an exhausted storage or work allowance.
	#[doc(hidden)]
	pub fn retain(
		&self,
		storage: &mut RetainedStorage,
		mut limits: CompileLimits,
	) -> Result<(usize, CompileLimits)> {
		let bytes = storage.measure(|walk| self.measure(walk, &mut limits))?;
		Ok((bytes, limits))
	}

	/// A schedule can admit several checked calls in a single transaction.
	pub(crate) fn measure(
		&self,
		walk: &mut crate::quantum::StagedStorage<'_>,
		limits: &mut CompileLimits,
	) -> Result<usize> {
		self.symbolic
			.callee
			.entry()
			.measure(walk, limits)?
			.checked_add(walk.actuals(self, limits)?)
			.ok_or(Error::StorageLimit)
	}

	pub(crate) fn actuals(&self) -> Result<[crate::quantum::DefinitionStorage; 4]> {
		let coefficients = self.arguments().try_fold(0usize, |sum, (_, target)| {
			sum.checked_add(target.coefficient_bytes()?)
				.ok_or(Error::StorageLimit)
		})?;
		crate::quantum::DefinitionStorage::actuals(
			&self.symbolic.targets,
			&self.symbolic.controls,
			&self.symbolic.angles,
			&self.arguments,
			coefficients,
		)
	}

	#[must_use]
	pub const fn symbolic(&self) -> &Invocation {
		&self.symbolic
	}
	#[cfg(feature = "templates")]
	pub(in crate::routine) fn resolved(&self) -> &[BoundArgument] {
		&self.arguments
	}

	/// Radian values and exact evidence in caller order.
	pub fn arguments(&self) -> impl ExactSizeIterator<Item = (f64, &BoundAngleTarget)> {
		self.arguments.iter().map(|arg| (arg.radians, &arg.target))
	}
}

impl Invocation {
	/// Use the actuals checked by the finite caller. Leave this invocation
	/// available for another parameter sweep, including after a failed bind.
	pub(crate) fn bind(&self, caller: &mut Bindings) -> Result<BoundInvocation> {
		let actuals = caller.for_owner(self.owner)?;
		let mut limits = caller.remaining;
		check_interface(self.callee.entry(), self.controls.len(), limits)?;
		work(&mut limits, 1)?;
		reserve(&mut limits, size_of::<BoundInvocation>())?;
		// The bound use keeps the original source Arc alive.
		reserve(&mut limits, size_of::<[usize; 4]>())?;
		reserve(&mut limits, size_of_val(self.angles()))?;
		// A temporary vector and the final Arc overlap during publication.
		reserve(&mut limits, bytes::<[BoundArgument; 2]>(self.angles.len())?)?;
		let mut angles = Vec::with_capacity(self.angles.len());
		for source in self.angles.iter() {
			let cost =
				usize::try_from(source.binding_work_estimate()?).map_err(|_| Error::WorkLimit)?;
			work(&mut limits, cost)?;
			if source.is_exact() {
				// Charge traversal before sizing. Allow four simultaneous
				// subexpressions and space for rational conversion and pi.
				let nodes = usize::try_from(source.equivalence_work_estimate()?)
					.map_err(|_| Error::WorkLimit)?;
				if bytes::<[usize; 2]>(nodes.max(2))? > limits.storage_bytes {
					return Err(Error::StorageLimit);
				}
				let retained = source.retained_bytes()?;
				reserve(&mut limits, retained)?;
				let scratch = bytes::<[u8; 4]>(retained)?
					.checked_add(256 * 1024)
					.ok_or(Error::StorageLimit)?;
				if scratch > limits.storage_bytes {
					return Err(Error::StorageLimit);
				}
			} else {
				reserve(&mut limits, source.retained_bytes()?)?;
			}
			let (radians, target) = source.evaluate_target(actuals)?;
			reserve(&mut limits, target.coefficient_bytes()?)?;
			angles.push(BoundArgument { radians, target });
		}
		caller.remaining = limits;
		Ok(BoundInvocation {
			symbolic: self.clone(),
			arguments: angles.into(),
		})
	}
}

#[derive(Debug)]
pub struct Definition {
	callee: Callee,
	exact: Vec<bool>,
}

impl Definition {
	pub(crate) fn new(
		child: Callee,
		storage: &mut RetainedStorage,
		max_matrix_bytes: usize,
		mut limits: CompileLimits,
	) -> Result<(Self, CompileLimits)> {
		let entry = child.entry();
		check_interface(entry, 0, limits)?;
		work(&mut limits, 1)?;
		if let Some(signs) = &entry.controls {
			reserve(&mut limits, size_of::<[usize; 2]>())?;
			reserve(&mut limits, size_of_val(signs.as_ref()))?;
		}
		let exact = opaque::required(entry, &mut limits)?;
		let (_, limits) = entry.reserve(storage, max_matrix_bytes, limits)?;
		Ok((
			Self {
				callee: child,
				exact,
			},
			limits,
		))
	}
	/// Bind the interface, leaving symbolic actuals in the caller's namespace.
	pub(crate) fn invoke(
		&self,
		caller: &ProvenanceGraph,
		wires: &[QubitId],
		controls: &[Control],
		angles: &[Angle],
		mut limits: CompileLimits,
	) -> Result<(Invocation, CompileLimits)> {
		let mut child = self.callee.clone();
		let entry: &mut Entry = match &mut child {
			Callee::Unitary(handle) => &mut handle.entry,
			Callee::Numerical(handle) => &mut handle.entry,
		};
		if wires.len() != entry.width {
			return Err(Error::Arity {
				expected: entry.width,
				actual: wires.len(),
			});
		}
		if angles.len() != entry.angles {
			return Err(Error::Binding);
		}
		check_interface(entry, controls.len(), limits)?;
		let count = check_wires(caller, wires, controls, &mut limits)?;
		let suffix = entry.controls.as_deref().unwrap_or_default();
		let width = entry
			.width
			.checked_sub(suffix.len())
			.ok_or(Error::InvalidId)?;
		let (targets, extra) = wires.split_at_checked(width).ok_or(Error::InvalidId)?;
		let signs = count.checked_sub(width).ok_or(Error::InvalidId)?;
		// Reserve the three Arc headers and the temporary control vector.
		work(&mut limits, 1)?;
		reserve(&mut limits, size_of::<[usize; 6]>())?;
		reserve(&mut limits, bytes::<QubitId>(width)?)?;
		reserve(&mut limits, bytes::<[Control; 2]>(signs)?)?;
		reserve(&mut limits, bytes::<Angle>(angles.len())?)?;
		for angle in angles {
			let nodes = usize::try_from(angle.equivalence_work_estimate()?)
				.map_err(|_| Error::WorkLimit)?;
			work(&mut limits, nodes)?;
			if bytes::<[u8; 512]>(nodes.max(2))? > limits.storage_bytes {
				return Err(Error::StorageLimit);
			}
			let parameter_count = caller.parameter_count();
			if angle
				.parameters()?
				.iter()
				.any(|p| p.owner() != caller.owner() || p.index() >= parameter_count)
			{
				return Err(Error::InvalidId);
			}
			reserve(&mut limits, angle.retained_bytes()?)?;
		}
		if angles
			.iter()
			.zip(&self.exact)
			.any(|(angle, &required)| required && !angle.is_exact())
		{
			return Err(Error::Unsupported("opaque compound angle substitution"));
		}

		let mut ordered = Vec::with_capacity(signs);
		ordered.extend_from_slice(controls);
		ordered.extend(
			extra
				.iter()
				.zip(suffix.iter())
				.map(|(&q, &sign)| Control::new(q, sign)),
		);
		entry.controls = None;
		entry.width = width;
		let adjoint = std::mem::take(&mut entry.adjoint);
		let repeat = std::mem::take(&mut entry.repeat);
		Ok((
			Invocation {
				callee: child,
				owner: caller.owner(),
				targets: targets.into(),
				controls: ordered.into(),
				angles: angles.into(),
				adjoint,
				repeat,
			},
			limits,
		))
	}
}

fn check_interface(entry: &Entry, outer: usize, limits: CompileLimits) -> Result<()> {
	if entry
		.width
		.checked_add(outer)
		.is_none_or(|width| width > limits.qubits)
	{
		return Err(Error::Budget("routine width"));
	}
	if entry.owner.call_frames(entry.id).ok_or(Error::InvalidId)? > limits.call_depth {
		return Err(Error::Budget("routine depth"));
	}
	Ok(())
}

fn check_wires(
	caller: &ProvenanceGraph,
	wires: &[QubitId],
	controls: &[Control],
	limits: &mut CompileLimits,
) -> Result<usize> {
	let count = wires
		.len()
		.checked_add(controls.len())
		.ok_or(Error::WorkLimit)?;
	work(limits, count)?;
	let operands = wires
		.iter()
		.copied()
		.chain(controls.iter().map(|c| c.qubit()));
	if operands.clone().any(|q| !caller.owns_qubit(q)) {
		return Err(Error::InvalidId);
	}
	// Sort only scratch indices. Control order determines a native profile.
	let scratch = bytes::<usize>(count)?;
	if scratch > limits.storage_bytes {
		return Err(Error::StorageLimit);
	}
	let mut indices = Vec::with_capacity(count);
	indices.extend(operands.map(QubitId::index));
	indices.sort_unstable();
	if indices.windows(2).any(|pair| pair.first() == pair.last()) {
		return Err(Error::DuplicateOperand);
	}
	Ok(count)
}

fn work(remaining: &mut CompileLimits, nodes: usize) -> Result<()> {
	remaining.nodes = remaining.nodes.checked_sub(nodes).ok_or(Error::WorkLimit)?;
	Ok(())
}

fn bytes<T>(count: usize) -> Result<usize> {
	count.checked_mul(size_of::<T>()).ok_or(Error::StorageLimit)
}

fn reserve(remaining: &mut CompileLimits, cost: usize) -> Result<()> {
	remaining.storage_bytes = remaining
		.storage_bytes
		.checked_sub(cost)
		.ok_or(Error::StorageLimit)?;
	Ok(())
}

// Distinct capabilities can require distinct forwarding declarations. Actual
// arguments and invocation modifiers always belong to the individual site.
#[derive(Default)]
pub(super) struct Imports<'a> {
	ids: BTreeMap<(SnapshotId, RoutineId, bool), RoutineId>,
	declarations: Vec<link::Import<'a>>,
}

impl Imports<'_> {
	pub(super) const fn is_empty(&self) -> bool {
		self.declarations.is_empty()
	}

	pub(super) fn link<K: Coherent>(
		self,
		program: &RoutineProgram,
		captures: &Captures,
		limits: CompileLimits,
	) -> super::Result<Routine<K>> {
		// The index only resolves repeated references. Keep declaration order
		// independent of the snapshots used for lookup.
		drop(self.ids);
		let linked = link::link(program, captures, &self.declarations, limits)?;
		linked.routine(linked.verified().program().entry)
	}
}

impl<'a> super::Import<'a> {
	pub(super) fn call(
		&mut self,
		call: &'a Invocation,
		formals: &BTreeMap<ParameterId, Angle>,
	) -> super::Result<()> {
		self.emit_call(call, call.angles(), |import, angle| {
			import.expression(angle, formals)
		})
	}

	pub(super) fn bound_call(&mut self, call: &'a BoundInvocation) -> super::Result<()> {
		self.emit_call(call.symbolic(), &call.arguments, |import, arg| {
			let heap = arg
				.target
				.coefficient_bytes()
				.map_err(|_| SemanticError::budget("bound call angle"))?;
			import.charge(heap)?;
			Ok(RoutineAngle::Bound {
				radians: arg.radians,
				target: Some(arg.target.clone()),
			})
		})
	}

	fn emit_call<A>(
		&mut self,
		call: &'a Invocation,
		actuals: &[A],
		angle: impl Fn(&mut Self, &A) -> super::Result<RoutineAngle>,
	) -> super::Result<()> {
		if self.history.graph.owner() != call.owner {
			return Err(SemanticError::invalid("foreign finite invocation"));
		}
		let key = call.import_key();
		let work = sum([call.targets.len(), call.controls.len(), actuals.len()])?;
		self.remaining_nodes = self
			.remaining_nodes
			.checked_sub(work)
			.ok_or_else(|| SemanticError::budget("finite call work"))?;
		let routine = if let Some(&id) = self.calls.ids.get(&key) {
			id
		} else {
			let count = self.calls.declarations.len();
			let index = sum([1, count])?;
			// Reserve the declaration plus 2 KiB per key. This covers a B-tree
			// node (11 key/ID pairs and 12 links) and two spare declaration
			// slots per key. Growing from n to 2n can hold 3n slots at once.
			let charge = sum([2048, size_of::<link::Import<'_>>()])?;
			self.charge(charge)?;
			self.limits.storage_bytes = super::subtract(self.limits.storage_bytes, charge)?;
			let id = self.program.routine_id(index);
			let declarations = &mut self.calls.declarations;
			if count == declarations.capacity() {
				declarations
					.try_reserve_exact(count.max(1))
					.map_err(|_| SemanticError::budget("finite import allocation"))?;
			}
			declarations.push(match &call.callee {
				Callee::Unitary(handle) => link::Import::new(id, handle),
				Callee::Numerical(handle) => link::Import::new(id, handle),
			});
			self.calls.ids.insert(key, id);
			id
		};
		self.charge(sum([
			super::bytes::<usize>(call.targets.len())?,
			super::bytes::<RoutineAngle>(actuals.len())?,
		])?)?;
		let mut angles = Vec::with_capacity(actuals.len());
		for a in actuals {
			angles.push(angle(self, a)?);
		}
		let binding = RoutineBinding {
			routine,
			angles,
			wires: (0..call.targets.len()).collect(),
		};
		self.emit_modified(
			CoherentOperation::Call(binding),
			call.targets(),
			call.controls(),
			call.adjoint,
			call.repeat,
		)
	}
}
