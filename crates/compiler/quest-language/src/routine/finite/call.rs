//! One retained coherent call. Its definition keeps its checked capability.
//! Only the invocation carries ordered extra controls, direction and count.
use crate::{
	Angle, BoundAngleTarget, ParameterId, Routine,
	quantum::{BoundRegion, Control, Error, QuantumRegion, QubitId, Result, RetainedStorage},
	routine::{Callee, Coherent, Entry, link},
	semantic::{CompileLimits, SemanticError, retained::sum},
	ssa::{
		Captures, CoherentOperation, RepeatCount, RoutineAngle, RoutineBinding, RoutineId,
		RoutineProgram, SnapshotId,
	},
};
use std::{collections::BTreeMap, sync::Arc};

#[derive(Debug, Clone)]
pub struct Invocation<A = Angle> {
	owner: u64,
	callee: Callee,
	targets: Arc<[QubitId]>,
	controls: Arc<[Control]>,
	angles: Arc<[A]>,
	adjoint: bool,
	repeat: RepeatCount,
}

impl<A> Invocation<A> {
	pub(crate) fn targets(&self) -> &[QubitId] {
		&self.targets
	}
	pub(crate) fn controls(&self) -> &[Control] {
		&self.controls
	}
	pub(crate) fn identity(&self) -> (SnapshotId, RoutineId, bool) {
		let entry = match &self.callee {
			Callee::Unitary(handle) => &handle.entry,
			Callee::Numerical(handle) => &handle.entry,
		};
		(
			entry.owner.snapshot(),
			entry.id,
			matches!(self.callee, Callee::Numerical(_)),
		)
	}
}

#[derive(Debug, Clone)]
pub struct BoundArgument {
	radians: f64,
	target: BoundAngleTarget,
}

impl Invocation<BoundArgument> {
	pub(crate) fn arguments(&self) -> impl ExactSizeIterator<Item = (f64, &BoundAngleTarget)> {
		self.angles.iter().map(|arg| (arg.radians, &arg.target))
	}
	pub(crate) const fn callee(&self, owner: u64) -> Result<&Callee> {
		if self.owner != owner {
			return Err(Error::InvalidId);
		}
		Ok(&self.callee)
	}
	pub(crate) const fn is_adjoint(&self) -> bool {
		self.adjoint
	}
	pub(crate) const fn repeat(&self) -> RepeatCount {
		self.repeat
	}
}

impl Invocation {
	/// Use the actuals checked by the finite caller. Leave this invocation
	/// available for another parameter sweep, including after a failed bind.
	pub(crate) fn bind(
		&self,
		caller: &BoundRegion,
		mut limits: CompileLimits,
	) -> Result<(Invocation<BoundArgument>, CompileLimits)> {
		if self.owner != caller.provenance().owner() {
			return Err(Error::InvalidId);
		}
		reserve(&mut limits, size_of::<Invocation<BoundArgument>>())?;
		reserve(&mut limits, size_of::<[usize; 2]>())?;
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
				let scratch = bytes::<[u8; 4]>(source.retained_bytes()?)?
					.checked_add(256 * 1024)
					.ok_or(Error::StorageLimit)?;
				if scratch > limits.storage_bytes {
					return Err(Error::StorageLimit);
				}
			}
			let (radians, target) = source.evaluate_target(caller.binding_storage())?;
			reserve(&mut limits, target.coefficient_bytes()?)?;
			angles.push(BoundArgument { radians, target });
		}
		Ok((
			Invocation {
				owner: self.owner,
				callee: self.callee.clone(),
				targets: self.targets.clone(),
				controls: self.controls.clone(),
				angles: angles.into(),
				adjoint: self.adjoint,
				repeat: self.repeat,
			},
			limits,
		))
	}

	/// Bind the interface, leaving symbolic actuals in the caller's namespace.
	/// All failure paths leave the caller and the allocation walk available.
	pub(crate) fn new(
		caller: &QuantumRegion,
		mut child: Callee,
		wires: &[QubitId],
		controls: &[Control],
		angles: &[Angle],
		storage: &mut RetainedStorage,
		mut limits: CompileLimits,
	) -> Result<(Self, CompileLimits)> {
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
		let count = check_wires(caller, wires, controls, &mut limits)?;
		let suffix = entry.controls.as_deref().unwrap_or_default();
		let width = entry
			.width
			.checked_sub(suffix.len())
			.ok_or(Error::InvalidId)?;
		let (targets, extra) = wires.split_at_checked(width).ok_or(Error::InvalidId)?;
		let signs = count.checked_sub(width).ok_or(Error::InvalidId)?;
		// Reserve the three Arc headers and the temporary control vector.
		reserve(&mut limits, size_of::<Self>())?;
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
			if angle
				.parameters()?
				.iter()
				.any(|p| p.owner() != caller.owner() || p.index() >= caller.parameters().len())
			{
				return Err(Error::InvalidId);
			}
			reserve(&mut limits, angle.retained_bytes()?)?;
		}
		let limits = entry.reserve(storage, caller.limits().max_matrix_bytes, limits)?;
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
			Self {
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

fn check_wires(
	caller: &QuantumRegion,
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
	if operands
		.clone()
		.any(|q| caller.qubit(q.index()).ok() != Some(q))
	{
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
	views: BTreeMap<(SnapshotId, RoutineId, bool), (RoutineId, &'a Callee)>,
}

impl Imports<'_> {
	pub(super) const fn is_empty(&self) -> bool {
		self.views.is_empty()
	}

	pub(super) fn link<K: Coherent>(
		self,
		program: &RoutineProgram,
		captures: &Captures,
		limits: CompileLimits,
	) -> super::Result<Routine<K>> {
		let imports = self
			.views
			.into_values()
			.map(|(local, child)| match child {
				Callee::Unitary(handle) => link::Import::new(local, handle),
				Callee::Numerical(handle) => link::Import::new(local, handle),
			})
			.collect::<Vec<_>>();
		let linked = link::link(program, captures, &imports, limits)?;
		linked.routine(linked.verified().program().entry)
	}
}

impl<'a> super::Import<'a> {
	pub(super) fn call(
		&mut self,
		call: &'a Invocation,
		formals: &BTreeMap<ParameterId, Angle>,
	) -> super::Result<()> {
		self.emit_call(call, |import, angle| import.expression(angle, formals))
	}

	pub(super) fn bound_call(&mut self, call: &'a Invocation<BoundArgument>) -> super::Result<()> {
		self.emit_call(call, |import, arg| {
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
		call: &'a Invocation<A>,
		angle: impl Fn(&mut Self, &A) -> super::Result<RoutineAngle>,
	) -> super::Result<()> {
		if self.history.graph.owner() != call.owner {
			return Err(SemanticError::invalid("foreign finite invocation"));
		}
		let key = call.identity();
		let work = sum([call.targets.len(), call.controls.len(), call.angles.len()])?;
		self.remaining_nodes = self
			.remaining_nodes
			.checked_sub(work)
			.ok_or_else(|| SemanticError::budget("finite call work"))?;
		let routine = if let Some(&(id, _)) = self.calls.views.get(&key) {
			id
		} else {
			// One B-tree node and the overlapping array of import declarations.
			let index = sum([1, self.calls.views.len()])?;
			let charge = sum([2048, size_of::<link::Import<'_>>()])?;
			self.charge(charge)?;
			self.limits.storage_bytes = super::subtract(self.limits.storage_bytes, charge)?;
			let id = self.program.routine_id(index);
			self.calls.views.insert(key, (id, &call.callee));
			id
		};
		self.charge(sum([
			super::bytes::<usize>(call.targets.len())?,
			super::bytes::<RoutineAngle>(call.angles.len())?,
		])?)?;
		let mut angles = Vec::with_capacity(call.angles.len());
		for a in call.angles.iter() {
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
