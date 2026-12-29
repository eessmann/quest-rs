//! Close one immutable dispatch over its own control-flow entry. No input
//! or backend can influence the classical transitions of this program.
use super::{
	Budget, DispatchId, GateSite, K, Matrices, Position, ProfileId, ProfileOperation, Reverse,
	Signs, Walk, invalid, operations, profile, storage, width,
};
use crate::vm::direct::{
	Apply, Coherent, Effects, Handlers, InterpreterLimits, Layout, Mode, PreparedDispatch,
	QuantumBackend, RunInputs, RunOutput, Runnable, RuntimeCause, RuntimeContext, RuntimeError,
	Visit, Workspace,
};
use crate::{
	NumericalOperator, QuantumPayload,
	quantum::GateAction,
	ssa::{BlockId, RoutineBody, RoutineId},
	vm::{
		GateRequest,
		direct::{
			Engine,
			prepared::{AdmissionEvent, Closed, PreparedGate},
		},
	},
};
use std::{convert::Infallible, num::NonZeroUsize, ops::ControlFlow};

// Keep two interpreter modes regardless of the caller's profile closure.
// Ordinary discovery owns no callback in the VM and passes profiles
// directly to its generic observer after the source checks.
trait BindingObserver {
	const ENABLED: bool;
	fn active(&self) -> bool {
		false
	}
	fn send(&mut self, _event: AdmissionEvent<'_>) -> bool {
		false
	}
}

impl BindingObserver for () {
	const ENABLED: bool = false;
}

// Refusing an event ends observation only. The VM must still find its
// first source error, with exactly the same limits and caller context.
type Observer<'a> = dyn FnMut(AdmissionEvent<'_>) -> ControlFlow<()> + 'a;

struct Observation<'a>(Option<&'a mut Observer<'a>>);

impl BindingObserver for Observation<'_> {
	const ENABLED: bool = true;

	fn active(&self) -> bool {
		self.0.is_some()
	}
	fn send(&mut self, event: AdmissionEvent<'_>) -> bool {
		if let Some(observe) = &mut self.0
			&& observe(event).is_break()
		{
			self.0 = None;
		}
		self.0.is_some()
	}
}

// A position can be visited many times with varying counts. A positive
// visit can activate the position, and no later zero can deactivate it.
struct Admission<B> {
	bindings: B,
	starts: Vec<Option<NonZeroUsize>>,
	sites: Vec<(Position, bool)>,
}

impl<'a, B: BindingObserver> Mode<'a> for &'a mut Admission<B> {
	type Error = Infallible;
	type Matrix = crate::vm::MatrixHandler<Self::Backend>;
	// A type parameter only. No backend is constructed or called.
	type Backend = crate::vm::prepared::NoBackend;
	const REPLAY: bool = false;
	const OBSERVE: bool = B::ENABLED;

	fn observing(&self) -> bool {
		self.bindings.active()
	}
	fn observe(&mut self, event: AdmissionEvent<'_>) -> bool {
		self.bindings.send(event)
	}
	fn entered(&mut self, start: usize) {
		// Entering the caller already consumed steps. A reference write
		// invalidates this invocation's start without growing the stack.
		self.starts.push(NonZeroUsize::new(start));
	}
	fn wrote(&mut self, owner: RoutineId, context: &[RuntimeContext]) {
		// Pair each active invocation with its caller. Forwarded references
		// keep the original slot even after indexing. A write changes inputs
		// below its owner, whose own locals reset on the next invocation.
		for (start, caller) in self.starts.iter_mut().zip(context).rev() {
			*start = None;
			if caller.region.index() == owner.index() {
				break;
			}
		}
	}
	fn returned(&mut self) -> Option<usize> {
		self.starts.pop().flatten().map(NonZeroUsize::get)
	}
	fn activate(&mut self, position: Position) -> super::Result<()> {
		let index = self
			.sites
			.binary_search_by_key(&position, |s| s.0)
			.map_err(|_| invalid())?;
		self.sites.get_mut(index).ok_or_else(invalid)?.1 = true;
		Ok(())
	}
	fn effects(&mut self) -> Option<&mut Effects<'a, Self::Backend, Self::Matrix>> {
		None
	}
}

// Sealed in this private module. A label can neither supply storage nor
// obtain it from a dispatch. Only the successful admission below creates it.
pub trait State {
	type Storage;
}
impl State for super::super::Prepared {
	type Storage = ();
}
impl<M> State for Closed<M> {
	type Storage = Evidence<M>;
}

pub struct Evidence<M> {
	matrix: Option<M>,
	output: RunOutput,
	workspace: Workspace,
	coherent: Coherent,
	active: Active,
	retained: usize,
	peak: usize,
}

// Inputs, branches and measurements are table-wide exclusions. Reset
// and channel requirements come from the verifier's reachable graph.
fn eligible(owner: &crate::ssa::VerifiedRoutineProgram) -> Result<(), RuntimeError<Infallible>> {
	use crate::ssa::{InstructionKind, Interface, Terminator};
	let reject = |reason| Err(RuntimeError::bare(RuntimeCause::Unsupported(reason)));
	let table = owner.program();
	if table
		.slots
		.iter()
		.any(|slot| slot.interface == Interface::Input)
	{
		return reject("collective runtime inputs");
	}
	for block in &table.blocks {
		if matches!(block.terminator, Some(Terminator::Branch { .. })) {
			return reject("collective classical control flow");
		}
		if block
			.instructions
			.iter()
			.any(|item| matches!(item.kind, InstructionKind::Measure))
		{
			return reject("measurement");
		}
	}
	if owner.reachable_reset() {
		return reject("reset");
	}
	if owner.requirements().channel() {
		return reject("channel");
	}
	Ok(())
}

impl PreparedDispatch {
	/// Charge only storage beyond the existing dispatch and verified owner.
	/// The run's interpreter limits remain independent of the enclosing
	/// allowance. Discard shape observations if admission fails.
	/// Supply the backend's matrix operation here. A higher-ranked
	/// function pointer can accept a fresh register borrow on every run.
	/// A gate-only backend needs no such operation.
	#[doc(hidden)]
	pub fn close<
		B: QuantumBackend,
		M: Copy + Fn(&mut B, crate::vm::MatrixRequest<'_>) -> Result<(), B::Error>,
	>(
		&self,
		limits: InterpreterLimits,
		allowance: usize,
		matrix: Option<M>,
		mut observe: impl FnMut(ProfileOperation<'_>),
	) -> super::Result<PreparedDispatch<Closed<M>>> {
		self.admit_closed(limits, allowance, matrix, false, (), |(), op| observe(op))
	}

	/// Stream evaluated bindings during the same checks that close the
	/// dispatch. Break stops all observations, including active profiles,
	/// while the VM still completes its checks. Observations confer no
	/// authority to replay the program.
	#[doc(hidden)]
	pub fn close_observed<
		B: QuantumBackend,
		M: Copy + Fn(&mut B, crate::vm::MatrixRequest<'_>) -> Result<(), B::Error>,
	>(
		&self,
		limits: InterpreterLimits,
		allowance: usize,
		matrix: Option<M>,
		mut observe: impl FnMut(AdmissionEvent<'_>) -> ControlFlow<()>,
	) -> super::Result<PreparedDispatch<Closed<M>>> {
		self.admit_observed(limits, allowance, matrix, false, &mut observe)
	}

	/// Retain only the displacement recorded in this publication. The
	/// compiler supplies its actual executable snapshot. Observe displaced
	/// source bindings in order, but omit them from active profiles.
	#[doc(hidden)]
	pub fn close_projected<
		B: QuantumBackend,
		M: Copy + Fn(&mut B, crate::vm::MatrixRequest<'_>) -> Result<(), B::Error>,
	>(
		&self,
		run: Runnable<'_>,
		limits: InterpreterLimits,
		allowance: usize,
		matrix: Option<M>,
		mut observe: impl FnMut(AdmissionEvent<'_>) -> ControlFlow<()>,
	) -> super::Result<PreparedDispatch<Closed<M>>> {
		if self.snapshot() != run.verified.snapshot() {
			return Err(invalid());
		}
		self.admit_observed(limits, allowance, matrix, true, &mut observe)
	}

	fn admit_observed<M: Copy>(
		&self,
		limits: InterpreterLimits,
		allowance: usize,
		matrix: Option<M>,
		projected: bool,
		observe: &mut Observer<'_>,
	) -> super::Result<PreparedDispatch<Closed<M>>> {
		self.admit_closed(
			limits,
			allowance,
			matrix,
			projected,
			Observation(Some(observe)),
			|bindings, op| {
				bindings.send(AdmissionEvent::Profile(op));
			},
		)
	}

	fn admit_closed<M: Copy, B: BindingObserver>(
		&self,
		limits: InterpreterLimits,
		allowance: usize,
		matrix: Option<M>,
		projected: bool,
		bindings: B,
		mut profile: impl FnMut(&mut B, ProfileOperation<'_>),
	) -> super::Result<PreparedDispatch<Closed<M>>> {
		if self.projected() != projected {
			return Err(RuntimeError::bare(RuntimeCause::InvalidVerifiedProgram(
				"projected dispatch",
			)));
		}
		let run = self.publication.runnable();
		eligible(run.verified)?;
		let layout = Layout::admit(run, limits)?;
		let mut budget = Budget::new(allowance, allowance);
		budget.retain(size_of::<PreparedDispatch<Closed<M>>>())?;
		let limits = InterpreterLimits {
			storage_bytes: limits
				.storage_bytes
				.min(allowance.saturating_sub(budget.retained)),
			..limits
		};
		let bytes = layout
			.required_bytes(run, limits)
			.filter(|&bytes| bytes <= limits.storage_bytes)
			.ok_or_else(storage)?;
		// Includes the typed output and the maximum exact-expression
		// scratch. Its physical allocation can still fail inside Dashu.
		budget.retain(bytes)?;
		// The run charge covers the larger of the output and error. In
		// replay both may be live, so reserve the smaller part as well.
		let output = self.output_storage().ok_or_else(storage)?;
		budget.retain(output.min(layout.capacity.failure().ok_or_else(storage)?))?;
		let positions = run.verified.reachable_blocks().flat_map(|block| {
			block
				.instructions
				.iter()
				.enumerate()
				.filter_map(move |(index, item)| {
					matches!(
						item.kind,
						K::Gate { .. } | K::Call { .. } | K::Payload { .. }
					)
					.then_some(((block.id, index), false))
				})
		});
		let mut sites = budget.reserve(positions.clone().count())?;
		sites.extend(positions);
		let suspended = layout.capacity.frames.saturating_sub(1);
		budget.live = suspended
			.checked_mul(size_of::<Option<NonZeroUsize>>())
			.ok_or_else(storage)?;
		budget.admit(0)?;
		let starts =
			super::super::super::storage::reserve(suspended).map_err(RuntimeError::bare)?;
		let mut admission = Admission {
			bindings,
			starts,
			sites,
		};
		let mut coherent = layout.coherent(run, limits)?;
		let mut workspace = Workspace::new(
			run,
			InterpreterLimits {
				storage_bytes: bytes,
				..limits
			},
			&layout.capacity,
		)
		.map_err(RuntimeError::bare)?;
		let output = workspace.drive(
			run,
			Some(self.publication()),
			&RunInputs::default(),
			&mut coherent,
			&mut admission,
			Engine::output,
		)?;
		drop(admission.starts);
		budget.live = 0;
		let (active, budget) = Active::discover(self, admission.sites, budget, |op| {
			profile(&mut admission.bindings, op);
		})?;
		if !active.matrices.is_empty() && matrix.is_none() {
			return Err(RuntimeError::bare(RuntimeCause::Unsupported("matrix")));
		}
		Ok(PreparedDispatch {
			publication: self.publication.clone(),
			storage: Evidence {
				matrix,
				output,
				workspace,
				coherent,
				active,
				retained: budget.retained,
				peak: budget.peak.get(),
			},
		})
	}
}

struct Active {
	sites: Vec<(Position, bool)>,
	widths: Vec<usize>,
	constants: Vec<bool>,
	matrices: Matrices,
}

impl Active {
	fn discover(
		dispatch: &PreparedDispatch,
		sites: Vec<(Position, bool)>,
		mut budget: Budget,
		mut observe: impl FnMut(ProfileOperation<'_>),
	) -> super::Result<(Self, Budget)> {
		let source = &dispatch.publication.profiles;
		let program = &dispatch.publication.program;
		let table = program.program();
		let mut widths = budget.reserve(source.rows.len())?;
		widths.resize(source.rows.len(), 0usize);
		let mut constants = budget.reserve(source.actions.len())?;
		constants.resize(source.actions.len(), false);
		let mut walk = Walk::new(program, budget);
		for &(position @ (block, index), active) in &sites {
			if !active {
				continue;
			}
			let item = table
				.blocks
				.get(block.index())
				.and_then(|b| b.instructions.get(index))
				.ok_or_else(invalid)?;
			match &item.kind {
				K::Gate { .. } if source.displaced(position) => {}
				K::Gate {
					gate, modifiers, ..
				} => observe(ProfileOperation::Gate(
					*gate,
					Signs::new(&[], &modifiers.controls),
				)),
				K::Payload { capture } => {
					let Some(QuantumPayload::Matrix { control_states, .. }) =
						program.captures().quantum.get(capture)
					else {
						return Err(invalid());
					};
					let signs = Signs::new(control_states, &[]);
					let matrix = walk.matrix(*capture, walk.budget.signs(signs)?)?;
					observe(ProfileOperation::Matrix(matrix, signs));
				}
				K::Call {
					region, modifiers, ..
				} => {
					let root = dispatch.publication.call(position).ok_or_else(invalid)?;
					walk.activate(
						&mut widths,
						root.profile(),
						*region,
						Signs::new(&[], &modifiers.controls),
						width(item),
					)?;
				}
				_ => return Err(invalid()),
			}
		}

		// Follow only the original publication's edges. A shared row gets
		// its maximum live lane width before it leaves the depth queue.
		walk.drain_with(|walk, id, routine, inherited, _| {
			let def = table.routine(routine).ok_or_else(invalid)?;
			let RoutineBody::Coherent(body) = &def.body else {
				return Err(invalid());
			};
			let parent = super::PreparedCall {
				publication: dispatch.publication.id,
				rows: &source.rows,
				id,
			};
			let width = *widths.get(id.0).ok_or_else(invalid)?;
			for (index, (request, _)) in operations(body, inherited).enumerate() {
				use profile::Step as Request;
				let mut child = |ordinal, edge: profile::Child<'_>| {
					let next = parent.child(index, ordinal).map_err(|_| invalid())?;
					walk.activate(&mut widths, next.profile(), edge.id, edge.signs, width)
				};
				match request {
					Request::Gate(gate, _, signs) => {
						if let Some(key) = source.constant(id.0, index) {
							*constants.get_mut(key).ok_or_else(invalid)? = true;
						}
						observe(ProfileOperation::Gate(gate, signs));
					}
					Request::Matrix(capture, signs) => {
						let matrix = walk.matrix(capture, walk.budget.signs(signs)?)?;
						observe(ProfileOperation::Matrix(matrix, signs));
					}
					Request::Call(edge) => child(0, edge)?,
					Request::Pair([a, b]) => {
						child(0, a)?;
						child(1, b)?;
					}
					Request::Skip => {}
				}
			}
			Ok(())
		})?;
		Ok((
			Self {
				sites,
				widths,
				constants,
				matrices: walk.profiles.matrices,
			},
			walk.budget,
		))
	}

	fn contains(&self, position: Position) -> bool {
		self.sites
			.binary_search_by_key(&position, |s| s.0)
			.ok()
			.and_then(|i| self.sites.get(i))
			.is_some_and(|s| s.1)
	}
}

impl Walk<'_> {
	fn activate(
		&mut self,
		widths: &mut [usize],
		id: ProfileId,
		routine: RoutineId,
		signs: Signs<'_>,
		width: usize,
	) -> super::Result<()> {
		let slot = widths.get_mut(id.0).ok_or_else(invalid)?;
		if *slot == 0 {
			let depth = self.program.call_frames(routine).ok_or_else(invalid)?;
			let key = (Reverse(depth), routine, self.budget.signs(signs)?);
			self.reserve_key(&key)?;
			self.pending.insert(key, (id, None));
		}
		*slot = (*slot).max(width);
		Ok(())
	}
}

#[doc(hidden)]
impl<M: Copy> PreparedDispatch<Closed<M>> {
	/// A source operation reached a positive visit, including displaced gates.
	#[must_use]
	pub fn active(&self, block: BlockId, index: usize) -> bool {
		self.storage.active.contains((block, index))
	}
	/// Interpreter charge within the retained total, including output.
	#[must_use]
	pub const fn interpreter_bytes(&self) -> usize {
		self.storage.workspace.state.limits.storage_bytes
	}

	/// Beyond the already charged publication and snapshot.
	#[must_use]
	pub const fn retained_bytes(&self) -> usize {
		self.storage.retained
	}
	#[must_use]
	pub const fn peak_bytes(&self) -> usize {
		self.storage.peak
	}
	#[must_use]
	pub fn prepared_routine_profiles(&self) -> usize {
		self.storage
			.active
			.widths
			.iter()
			.filter(|&&n| n != 0)
			.count()
	}

	pub fn fixed_gates(&self) -> impl Iterator<Item = (DispatchId, GateRequest<'_>)> {
		self.publication
			.entries
			.iter()
			.filter(|e| self.storage.active.contains(e.position))
			.flat_map(|e| e.requests(self.publication.id))
	}
	pub fn constant_actions(&self) -> impl Iterator<Item = (usize, &GateAction)> {
		self.publication
			.profiles
			.actions
			.iter()
			.enumerate()
			.zip(&self.storage.active.constants)
			.filter_map(|(entry, &active)| active.then_some(entry))
	}
	pub fn matrices(&self) -> impl ExactSizeIterator<Item = (usize, &NumericalOperator, &[bool])> {
		self.storage
			.active
			.matrices
			.iter()
			.map(|((key, signs), matrix)| (*key, matrix, signs.as_slice()))
	}
	pub fn gates(&self) -> impl Iterator<Item = (DispatchId, PreparedGate<'_>)> {
		let publication = &self.publication;
		let table = publication.program.program();
		let late = publication
			.profiles
			.occurrences()
			.flat_map(move |(site, width)| {
				let count = match site {
					GateSite::Procedure(block, index) => {
						if self
							.storage
							.active
							.contains((BlockId::new(table.id, block), index))
						{
							width
						} else {
							0
						}
					}
					GateSite::Coherent(row, _) => self
						.storage
						.active
						.widths
						.get(row)
						.copied()
						.unwrap_or_default(),
					GateSite::Builtin(..) => 0,
				};
				(0..count)
					.map(move |lane| (publication.id.dispatch(site, lane), PreparedGate::LateBound))
			});
		self.fixed_gates()
			.map(|(id, request)| (id, PreparedGate::Fixed(request)))
			.chain(late)
	}
	#[must_use]
	pub const fn output(&self) -> &RunOutput {
		&self.storage.output
	}

	pub fn replay<B: QuantumBackend>(
		&mut self,
		backend: &mut B,
	) -> Result<(), RuntimeError<B::Error>>
	where
		M: Fn(&mut B, crate::vm::MatrixRequest<'_>) -> Result<(), B::Error>,
	{
		self.execute(backend, None)
	}

	/// Only the original projected dispatch may receive displaced requests.
	pub fn replay_projected<B: QuantumBackend>(
		&mut self,
		dispatch: &PreparedDispatch,
		backend: &mut B,
		mut visit: impl FnMut(
			&mut B,
			BlockId,
			usize,
			GateRequest<'_>,
		) -> Result<(), RuntimeCause<B::Error>>,
	) -> Result<(), RuntimeError<B::Error>>
	where
		M: Fn(&mut B, crate::vm::MatrixRequest<'_>) -> Result<(), B::Error>,
	{
		if !std::sync::Arc::ptr_eq(&self.publication, &dispatch.publication) {
			return Err(RuntimeError::bare(RuntimeCause::InvalidVerifiedProgram(
				"different dispatch",
			)));
		}
		self.execute(backend, Some(&mut visit))
	}

	fn execute<'a, B: QuantumBackend>(
		&'a mut self,
		backend: &'a mut B,
		visit: Option<&'a mut Visit<'a, B>>,
	) -> Result<(), RuntimeError<B::Error>>
	where
		M: Fn(&mut B, crate::vm::MatrixRequest<'_>) -> Result<(), B::Error>,
	{
		if self.projected() != visit.is_some() {
			return Err(RuntimeError::bare(RuntimeCause::InvalidVerifiedProgram(
				"projected dispatch",
			)));
		}
		let run = self.publication.runnable();
		let handlers = Handlers {
			program: run.verified,
			matrix: self.storage.matrix,
			channel: None,
		};
		let workspace = &mut self.storage.workspace;
		workspace.registers.clear();
		workspace.stack.clear();
		workspace.scratch.operands.0.clear();
		workspace.state.context.clear();
		workspace.state.steps = 0;
		workspace.state.location = None;
		workspace
			.drive(
				run,
				Some(&self.publication),
				&RunInputs::default(),
				&mut self.storage.coherent,
				Apply::<_, true, _>(Effects {
					handlers,
					backend,
					visit,
				}),
				|_| Ok(()),
			)
			.map_err(|mut error| {
				// The classical inputs, operation order and all captures are
				// sealed. A different result here is an interpreter defect.
				if !matches!(
					error.cause,
					RuntimeCause::Backend(_) | RuntimeCause::InvalidVerifiedProgram(_)
				) {
					error.cause =
						RuntimeCause::InvalidVerifiedProgram("admitted closed execution changed");
				}
				error
			})
	}
}
