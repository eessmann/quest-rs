//! Prepare shared routine profiles and optionally specialize fixed entry
//! operations without executing a program or choosing a path.
mod profiles;
use super::{
	InterpreterLimits, K, Layout, RunInputs, Runnable, RuntimeCause, RuntimeError, Workspace,
	checks, classical,
	dispatch::{Builtin, Lane},
};
#[doc(hidden)]
pub use crate::vm::caller::Progress;
use crate::{
	ssa::{SnapshotId, VerifiedRoutineProgram},
	vm::{
		DispatchId, GateRequest,
		prepared::{Position, PublicationId},
	},
};
#[doc(hidden)]
pub use profiles::finite::{
	CheckedSite, FiniteDispatch, FiniteSite, PreparedInvocations, ProfileOperation,
};
use std::{convert::Infallible, sync::Arc};

/// Observations from one closed admission in caller check order, followed
/// by the active profiles. Discard the entire stream if admission fails.
#[doc(hidden)]
#[derive(Clone, Copy)]
pub enum AdmissionEvent<'a> {
	/// One visit to a procedure, including the resolved repeat count.
	Procedure(usize),
	/// One evaluated scalar or a row-major array. The checked signature
	/// fixes the shape, including singleton axes.
	ProcedureValue(&'a [crate::classical::ScalarValue]),
	/// The original array slot and selected relative range in scalar
	/// elements. Procedure references cannot bind individual bits.
	ProcedureReference {
		slot: usize,
		start: usize,
		len: usize,
	},
	/// A coherent invocation followed by its operands and actuals.
	Call {
		count: usize,
		adjoint: bool,
		controls: &'a [crate::quantum::ControlState],
	},
	/// Physical wire interval in instruction order, before broadcast.
	/// Coherent calls put explicit controls last, builtins put them first.
	Operand {
		base: usize,
		width: usize,
	},
	/// Each builtin lane once, regardless of optional specialization.
	Builtin {
		count: usize,
		request: &'a GateRequest<'a>,
	},
	/// Followed by evaluated angles and wire intervals. The checked gate
	/// fixes the signs and direction, and no lane exists at zero.
	ZeroBuiltin,
	/// Ordered physical wires. The capture fixes the signed control prefix.
	Payload(&'a [usize]),
	/// An empty slice denotes the global barrier.
	Barrier(&'a [usize]),
	/// One root or child argument in formal order.
	Actual(f64),
	/// A routine's scalar phase before the inherited direction is applied.
	Phase(f64),
	/// Includes source angles required by a checked edit.
	GateAngle(f64),
	Profile(ProfileOperation<'a>),
}

/// Fixed lanes borrow their complete request. Late-bound lanes receive their
/// actual wires, arguments and direction at the backend on every use.
#[derive(Debug, Clone, Copy)]
pub enum PreparedGate<'a> {
	Fixed(GateRequest<'a>),
	LateBound,
}

#[derive(Debug)]
pub(super) struct Occurrence {
	position: Position,
	repeat: usize,
	pub(super) steps: usize,
	lanes: Vec<Lane>,
}

impl Occurrence {
	pub(super) fn observe(&self, mut observe: impl FnMut(AdmissionEvent<'_>) -> bool) {
		for lane in &self.lanes {
			if !observe(AdmissionEvent::Builtin {
				count: self.repeat,
				request: &lane.request(),
			}) {
				break;
			}
		}
	}

	// Check the entire occurrence before allocating any of its lanes.
	// An optional miss leaves the allowance for a smaller later occurrence.
	fn fixed(
		position: Position,
		builtin: &Builtin<'_>,
		used: usize,
		limit: usize,
	) -> Option<(Self, usize)> {
		let width = builtin.width();
		let broadcast = builtin
			.power
			.builtin::<Infallible>(width, usize::MAX)
			.ok()?;
		let steps = broadcast.steps();
		let count = if steps == 0 { 0 } else { width.get() };
		let bytes = builtin
			.lane_bytes()?
			.checked_mul(count)?
			.checked_add(used)?;
		if bytes > limit {
			return None;
		}
		let mut lanes = Vec::new();
		lanes.try_reserve_exact(count).ok()?;
		for (index, inverse) in broadcast.lanes().take(count) {
			let mut lane = builtin.lane().ok()?;
			lane.bind(builtin, index, inverse);
			lanes.push(lane);
		}
		let occurrence = Self {
			position,
			steps,
			repeat: builtin.power.count(),
			lanes,
		};
		Some((occurrence, bytes))
	}

	fn requests(
		&self,
		publication: PublicationId,
	) -> impl Iterator<Item = (DispatchId, GateRequest<'_>)> {
		self.lanes
			.iter()
			.enumerate()
			.map(move |(index, lane)| (publication.lane(self.position, index), lane.request()))
	}
}

pub(in crate::vm) use profiles::{PreparedCall, ProfileId};

#[derive(Debug)]
pub(super) struct Publication {
	entry: crate::ssa::BlockId,
	program: VerifiedRoutineProgram,
	projected: bool,
	profiles: profiles::Profiles,
	id: PublicationId,
	entries: Vec<Occurrence>,
	bytes: usize,
}

/// Backend storage to use with this lane. Only fixed lanes retain operands.
#[doc(hidden)]
pub enum GateBinding {
	Fixed,
	Constant(usize),
	Dynamic,
}

/// Type label for a publication awaiting run inputs.
///
/// ```compile_fail,E0423
/// use quest_language::vm::direct::prepared::Prepared;
/// let forged = Prepared(());
/// ```
#[doc(hidden)]
pub struct Prepared(());

/// Type label for a publication admitted for repeated execution.
/// No state or proof is available through the label.
///
/// ```compile_fail,E0423
/// use quest_language::vm::direct::prepared::Closed;
/// let forged = Closed::<fn()>(std::marker::PhantomData);
/// ```
#[doc(hidden)]
pub struct Closed<M>(std::marker::PhantomData<fn() -> M>);

/// One immutable publication and the private storage appropriate to its state.
///
/// Prepared handles share lanes and IDs. Successful admission grants exclusive
/// access to replay with the original publication and frozen output.
///
/// ```compile_fail,E0599
/// use quest_language::vm::direct::prepared::PreparedDispatch;
/// fn unadmitted(d: &PreparedDispatch) {
///     let _ = d.output();
/// }
/// ```
///
/// ```compile_fail,E0599
/// use quest_language::vm::{QuantumBackend, direct::prepared::PreparedDispatch};
/// fn unadmitted<B: QuantumBackend>(d: &mut PreparedDispatch, b: &mut B) {
///     let _ = d.replay(b);
/// }
/// ```
///
/// ```compile_fail,E0616
/// use quest_language::vm::direct::prepared::{Closed, PreparedDispatch};
/// fn extract<M>(d: &PreparedDispatch<Closed<M>>) {
///     let _ = &d.storage;
/// }
/// ```
///
/// ```compile_fail,E0277
/// use quest_language::vm::direct::prepared::PreparedDispatch;
/// struct Unchecked;
/// fn substitute(_: &PreparedDispatch<Unchecked>) {}
/// ```
///
/// ```compile_fail,E0308
/// use quest_language::vm::direct::prepared::{Closed, PreparedDispatch};
/// fn as_open<M>(d: &PreparedDispatch<Closed<M>>) -> &PreparedDispatch { d }
/// ```
pub struct PreparedDispatch<S: profiles::closed::State = Prepared> {
	publication: Arc<Publication>,
	storage: S::Storage,
}

impl Clone for PreparedDispatch {
	fn clone(&self) -> Self {
		Self {
			publication: self.publication.clone(),
			storage: (),
		}
	}
}

impl std::fmt::Debug for PreparedDispatch {
	fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		formatter
			.debug_tuple("PreparedDispatch")
			.field(&self.publication)
			.finish()
	}
}

impl<S: profiles::closed::State> PreparedDispatch<S> {
	pub(super) fn publication(&self) -> &Publication {
		&self.publication
	}

	/// Number of allocated wires, excluding the procedures' reference slots.
	#[doc(hidden)]
	#[must_use]
	pub fn num_qubits(&self) -> Option<usize> {
		self.publication
			.program
			.program()
			.slots
			.iter()
			.try_fold(0usize, |n, slot| n.checked_add(super::slot_width(slot)))
	}

	/// Bytes of owned results for one shot of this publication.
	#[doc(hidden)]
	#[must_use]
	pub fn output_storage(&self) -> Option<usize> {
		crate::vm::storage::output_storage_inner(&self.publication.program.program().slots)
	}

	/// Resolve a lane only within the publication that issued it.
	#[doc(hidden)]
	#[must_use]
	pub fn binding(&self, id: DispatchId) -> Option<GateBinding> {
		use crate::vm::prepared::Site;
		Some(match id.site(self.publication.id)? {
			Site::Builtin(..) => GateBinding::Fixed,
			Site::Procedure(..) => GateBinding::Dynamic,
			Site::Coherent(profile, index) => self.publication.profiles.binding(profile, index),
		})
	}

	pub(super) fn snapshot(&self) -> SnapshotId {
		self.publication.program.snapshot()
	}

	pub(super) fn projected(&self) -> bool {
		self.publication.projected
	}

	/// Snapshot storage includes the immutable capture bank. Backends
	/// retaining this publication charge it once across all signed profiles.
	#[doc(hidden)]
	#[must_use]
	pub fn program_bytes(&self) -> usize {
		self.publication.program.retained_bytes()
	}
}

impl PreparedDispatch {
	fn new(publication: Publication) -> Self {
		Self {
			publication: Arc::new(publication),
			storage: (),
		}
	}

	/// Check an immutable input set once before running a batch.
	#[doc(hidden)]
	pub fn admit_inputs<'a, E>(
		&self,
		inputs: &'a RunInputs,
	) -> Result<super::AdmittedInputs<'a>, RuntimeError<E>> {
		self.publication.runnable().admit(inputs)
	}

	/// Execute a portable dispatch with the checked inputs of this snapshot.
	/// Projected dispatches still require their owning terminal publication.
	#[doc(hidden)]
	pub fn run_admitted<B: super::QuantumBackend>(
		&self,
		backend: &mut B,
		inputs: &super::AdmittedInputs<'_>,
		limits: InterpreterLimits,
	) -> Result<super::RunOutput, RuntimeError<B::Error>> {
		super::run_admitted(self.publication.runnable(), self, backend, inputs, limits)
	}

	/// Resolved actions of coherent gates, one per definition site.
	/// The backend supplies both directions and binds actual operands at use.
	#[doc(hidden)]
	#[must_use]
	pub fn constant_actions(&self) -> &[crate::quantum::GateAction] {
		&self.publication.profiles.actions
	}

	/// Only these lanes have operands which can be retained by a backend.
	#[doc(hidden)]
	pub fn fixed_gates(&self) -> impl Iterator<Item = (DispatchId, GateRequest<'_>)> {
		self.publication
			.entries
			.iter()
			.flat_map(|entry| entry.requests(self.publication.id))
	}

	/// Distinct capture and ordered-sign pairs. Both directions use the
	/// same immutable operator. Actual wire bindings arrive at dispatch.
	pub fn matrices(
		&self,
	) -> impl ExactSizeIterator<Item = (usize, &crate::NumericalOperator, &[bool])> {
		self.publication.profiles.matrices()
	}

	/// Each reachable channel is already checked against its own tolerance.
	pub fn channels(&self) -> impl Iterator<Item = (usize, &crate::KrausChannel)> {
		self.publication.program.reachable_channels()
	}

	/// Includes a reset in either successor of a reachable conditional.
	#[must_use]
	pub fn requires_reset(&self) -> bool {
		self.publication.program.reachable_reset()
	}

	/// Active coherent definitions and ordered signs, excluding the CFG.
	#[doc(hidden)]
	#[must_use]
	pub fn prepared_routine_profiles(&self) -> usize {
		self.publication.profiles.profile_count()
	}

	/// The number of prepared occurrences, including fixed zero powers.
	#[must_use]
	pub fn occurrences(&self) -> usize {
		self.publication
			.entries
			.len()
			.saturating_add(self.publication.profiles.count())
	}

	/// The publication and its retained lanes, excluding the program and run scratch.
	#[must_use]
	pub fn retained_bytes(&self) -> usize {
		self.publication.bytes
	}

	/// Report each lane once in ascending ID order. Repeats, adjoints and
	/// distinct callers share a lane for the same gate occurrence, ordered
	/// control signs and broadcast ordinal. For `LateBound`, use the
	/// request supplied to the backend on every visit.
	pub fn gates(&self) -> impl Iterator<Item = (DispatchId, PreparedGate<'_>)> {
		self.fixed_gates()
			.map(|(id, request)| (id, PreparedGate::Fixed(request)))
			.chain(
				self.publication
					.profiles
					.gates(self.publication.id)
					.map(|id| (id, PreparedGate::LateBound)),
			)
	}
}

impl Publication {
	// Keep the runnable private. A projected dispatch must never make its
	// original program available for unfiltered execution.
	const fn runnable(&self) -> Runnable<'_> {
		Runnable {
			verified: &self.program,
			entry: self.entry,
		}
	}

	pub(super) fn call(&self, position: Position) -> Option<PreparedCall<'_>> {
		self.profiles.call(self.id, position)
	}

	pub(super) fn builtin(&self, position: Position) -> Option<impl Fn(usize) -> DispatchId> {
		let site = self.profiles.builtin(position)?;
		Some(move |lane| self.id.dispatch(site, lane))
	}

	pub(super) fn fixed(
		&self,
		position: Position,
	) -> Option<(
		&Occurrence,
		impl Iterator<Item = (DispatchId, GateRequest<'_>)>,
	)> {
		let index = self
			.entries
			.binary_search_by_key(&position, |entry| entry.position)
			.ok()?;
		let entry = self.entries.get(index)?;
		let requests = (0..entry.repeat).flat_map(move |_| entry.requests(self.id));
		Some((entry, requests))
	}
	fn reserve(
		runnable: Runnable<'_>,
		limit: usize,
		peak: usize,
		projection: Option<&Projection<'_>>,
	) -> Result<Self, RuntimeError<Infallible>> {
		// Include the caller handle and both reference counts. The verified
		// program already owns and accounts for the capture bank.
		const BASE: usize =
			size_of::<PreparedDispatch>() + size_of::<[usize; 2]>() + size_of::<Publication>();
		let storage_limit = || RuntimeError::bare(RuntimeCause::StorageLimit);
		let program = runnable.verified;
		let (profiles, base, candidates) =
			profiles::discover(program, BASE, limit, peak, projection)?;
		let capacity = limit
			.checked_sub(base)
			.and_then(|n| n.checked_div(size_of::<Occurrence>()))
			.ok_or_else(storage_limit)?
			.min(candidates);
		let mut entries = Vec::new();
		entries
			.try_reserve_exact(capacity)
			.map_err(|_| RuntimeError::bare(RuntimeCause::Allocation))?;
		let bytes = entries
			.capacity()
			.checked_mul(size_of::<Occurrence>())
			.and_then(|n| n.checked_add(base))
			.filter(|&n| n <= limit)
			.ok_or_else(storage_limit)?;
		Ok(Self {
			entry: runnable.entry,
			program: program.clone(),
			projected: projection.is_some(),
			profiles,
			id: PublicationId::fresh()?,
			entries,
			bytes,
		})
	}
}

/// Prepare reachable routine profiles, then use remaining storage for
/// fixed entry builtins. Preparation never invokes a backend.
/// # Errors
/// Rejects empty step or frame budgets, exhausted IDs and insufficient mandatory storage.
pub fn prepare_dispatch(
	runnable: Runnable<'_>,
	limits: InterpreterLimits,
) -> Result<PreparedDispatch, RuntimeError<Infallible>> {
	prepare(runnable, limits, None)
}

type Projection<'a> = dyn Fn(crate::ssa::BlockId, usize) -> bool + 'a;

/// Keep only surviving CFG gates. Displaced gates still execute their
/// source checks and step debits at their original positions.
#[doc(hidden)]
pub fn prepare_projected(
	runnable: Runnable<'_>,
	limits: InterpreterLimits,
	include: &Projection<'_>,
) -> Result<PreparedDispatch, RuntimeError<Infallible>> {
	prepare(runnable, limits, Some(include))
}

fn prepare(
	runnable: Runnable<'_>,
	limits: InterpreterLimits,
	projection: Option<&Projection<'_>>,
) -> Result<PreparedDispatch, RuntimeError<Infallible>> {
	if limits.steps == 0 {
		return Err(RuntimeError::bare(RuntimeCause::StepLimit));
	}
	if limits.call_frames == 0 {
		return Err(RuntimeError::bare(RuntimeCause::FrameLimit));
	}
	let storage_limit = || RuntimeError::bare(RuntimeCause::StorageLimit);
	let layout = Layout::new(runnable, limits.call_frames).ok_or_else(storage_limit)?;
	let limit = layout
		.required_bytes(runnable, limits)
		.and_then(|scratch| limits.storage_bytes.checked_sub(scratch))
		.ok_or_else(storage_limit)?;
	let publication = Publication::reserve(runnable, limit, limits.storage_bytes, projection)?;
	if publication.entries.capacity() == 0 {
		return Ok(PreparedDispatch::new(publication));
	}
	specialize(runnable, limits, limit, &layout, publication)
}

fn specialize(
	runnable: Runnable<'_>,
	limits: InterpreterLimits,
	limit: usize,
	layout: &Layout,
	mut publication: Publication,
) -> Result<PreparedDispatch, RuntimeError<Infallible>> {
	let program = runnable.verified;
	let table = program.program();
	let blocks = program
		.reachable_blocks()
		.filter(|block| block.region == table.entry);
	let mut workspace =
		Workspace::new(runnable, limits, &layout.capacity).map_err(RuntimeError::bare)?;
	let inputs = RunInputs::default();
	let frame = &mut workspace.frame;
	let scratch = &mut workspace.scratch;
	let registers = &mut workspace.registers;
	let allocation = &workspace.allocation;
	for block in blocks {
		let previous = registers.push(block);
		// Every predecessor returns the same whole slots in the order checked
		// by ownership verification. No branch choice or loop trip is needed.
		if block.id != runnable.entry {
			let positions = table
				.slots
				.iter()
				.zip(allocation)
				.filter(|(slot, wire)| slot.region == table.entry && wire.width != 0);
			for (argument, (_, &wires)) in block.linear_arguments.iter().zip(positions) {
				let _ = registers.set::<Infallible>(argument.id, wires);
			}
		}
		for (index, item) in block.instructions.iter().enumerate() {
			if publication.entries.len() == publication.entries.capacity() {
				return Ok(PreparedDispatch::new(publication));
			}
			match &item.kind {
				K::Constant(_)
				| K::Unary { .. }
				| K::Binary { .. }
				| K::Cast { .. }
				| K::GateParameter { .. }
				| K::Capture { .. }
				| K::Builtin { .. } => {
					let _ = classical::evaluate::<_, _, Infallible>(
						frame,
						item,
						&table.slots,
						&inputs,
						&program.captures().scalars,
						|| {},
					);
				}
				K::CheckedTake { .. } => {
					// Even when a run input is unknown, the held prefix is
					// forwarded before the first check. PutHeld restores it.
					if let Some(operation) = item
						.linear_results
						.get(item.linear_operands.len())
						.and_then(|first| registers.consumer(first.id))
						.and_then(|i| block.instructions.get(i))
					{
						let _ = scratch.check::<Infallible>(
							frame,
							table,
							Some(usize::MAX),
							registers,
							item,
							operation,
						);
					}
					continue;
				}
				K::Gate { .. }
					if !publication.projected
						|| !publication.profiles.displaced((block.id, index)) =>
				{
					// The checked group records its power only after every
					// bound and the distinctness check have succeeded.
					let power = match item
						.linear_operands
						.first()
						.and_then(|id| registers.selection(*id))
					{
						Some(group) if group.power.is_none() => continue,
						Some(group) => group.power,
						None => None,
					};
					if let Ok(builtin) = Builtin::resolve::<Infallible>(
						frame,
						registers,
						&mut scratch.wires,
						item,
						power,
					) && let Some((occurrence, bytes)) =
						Occurrence::fixed((block.id, index), &builtin, publication.bytes, limit)
					{
						publication.entries.push(occurrence);
						publication.bytes = bytes;
					}
				}
				_ => {}
			}
			let _ = checks::transport::<_, _, Infallible>(allocation, item, registers);
		}
		registers.pop(previous);
	}
	Ok(PreparedDispatch::new(publication))
}
