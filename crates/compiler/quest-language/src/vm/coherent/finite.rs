//! Stream a finite invocation through the same bounded binding and replay
//! used at coherent calls in the interpreter. The caller pays for the
//! checked walk before any request, including all fixed repetitions.
use super::{
	Coherent, Fault, InterpreterLimits, Invocation, Progress, QuantumBackend, RuntimeCause,
	RuntimeError, Wires, reserve,
};
use crate::{
	quantum::{Control, ControlState, Error, Result},
	routine::{
		BoundInvocation,
		inspect::{self, RoutineDefinition},
	},
	vm::{caller, interface::Handlers, repetition::BoundPower},
};
use std::{convert::Infallible, num::NonZeroUsize};

/// Boundaries inside the stored call, in execution order. Borrowed
/// operands belong to the current visit, including inherited controls.
#[derive(Clone, Copy)]
pub enum NestedCall<'a> {
	Enter {
		targets: &'a [usize],
		controls: &'a [super::QuantumControl],
		adjoint: bool,
	},
	Leave,
}

pub(super) type Boundary<B> =
	fn(&mut B, NestedCall<'_>) -> std::result::Result<(), <B as QuantumBackend>::Error>;

pub struct FiniteReplay<'a> {
	call: &'a BoundInvocation,
	definition: RoutineDefinition<'a>,
	work: usize,
	sizing_bytes: usize,
	operands_bytes: usize,
}

impl<'a> FiniteReplay<'a> {
	/// Inspect the checked layout under a reserved work allowance. This pass
	/// only reads counts and cached expression sizes. It allocates nothing.
	/// # Errors
	/// Rejects an exhausted allowance or unrepresentable layout.
	pub fn new(call: &'a BoundInvocation, allowance: usize) -> Result<Self> {
		let symbolic = call.symbolic();
		let definition = inspect::invocation(symbolic);
		let controls = symbolic.controls().len();
		let wires = symbolic
			.targets()
			.len()
			.checked_add(controls)
			.ok_or(Error::StorageLimit)?;
		let angles = call.arguments().len();
		let operands_bytes = wires
			.checked_mul(size_of::<Wires>())
			.and_then(|n| n.checked_add(controls.checked_mul(size_of::<ControlState>())?))
			.and_then(|n| n.checked_add(angles.checked_mul(size_of::<f64>())?))
			.ok_or(Error::StorageLimit)?;
		let table = definition.owner().program();
		let work = table
			.slots
			.len()
			.saturating_add(table.routines.len())
			.saturating_add(wires)
			.saturating_add(angles);
		let (scan, sizing_bytes) =
			caller::sizing(table, allowance.checked_sub(work).ok_or(Error::WorkLimit)?)?;
		Ok(Self {
			call,
			definition,
			work: work.saturating_add(scan),
			sizing_bytes,
			operands_bytes,
		})
	}

	/// Temporary space needed to measure exact expressions.
	#[must_use]
	pub const fn sizing_bytes(&self) -> usize {
		self.sizing_bytes
	}

	/// # Errors
	/// Rejects insufficient space for the caller and all live replay buffers.
	pub fn storage_bytes(&self, limit: usize) -> Result<usize> {
		if limit < self.sizing_bytes {
			return Err(Error::StorageLimit);
		}
		let limits = InterpreterLimits {
			steps: 0,
			call_frames: self.definition.call_frames(),
			storage_bytes: limit,
		};
		super::storage_bytes(
			self.definition.owner(),
			limits,
			self.call.symbolic().controls().len(),
		)
		.and_then(|n| n.checked_add(self.operands_bytes))
		.filter(|&n| n <= limit)
		.ok_or(Error::StorageLimit)
	}

	/// Check every distinct argument path, commit the actual work through
	/// `charge`, then stream in execution order without a second gate list.
	/// # Errors
	/// Reports admission, allocation and backend failures before returning.
	pub fn run<B: QuantumBackend>(
		self,
		allowance: usize,
		storage: usize,
		backend: &mut B,
		boundary: Option<Boundary<B>>,
		charge: impl FnOnce(usize) -> std::result::Result<(), B::Error>,
	) -> std::result::Result<usize, RuntimeError<B::Error>> {
		let limits = InterpreterLimits {
			steps: allowance
				.checked_sub(self.work)
				.ok_or_else(|| Fault::bare(RuntimeCause::StepLimit).finish())?,
			call_frames: self.definition.call_frames(),
			storage_bytes: storage
				.checked_sub(self.operands_bytes)
				.ok_or_else(|| Fault::bare(RuntimeCause::StorageLimit).finish())?,
		};
		let symbolic = self.call.symbolic();
		let mut walk = Coherent::new(
			Handlers::<B>::finite(self.call)?.program,
			limits,
			symbolic.controls().len(),
		)?;

		let mut operands = Operands::new(
			symbolic
				.targets()
				.len()
				.saturating_add(symbolic.controls().len()),
			symbolic.controls().len(),
			self.call.arguments().len(),
		)?;
		operands.load(self.call);
		let invocation = operands.invocation(self.call);
		let progress = Progress {
			context: &[],
			steps: 0,
			instruction: 0,
			span: None,
			completed_measurements: 0,
			completed_resets: 0,
		};
		let admitted = walk.bindings.admit(invocation, progress)?;
		let work = self.work.saturating_add(admitted.steps());
		charge(work).map_err(|error| Fault::bare(RuntimeCause::Backend(error)).finish())?;
		super::Walk {
			scratch: &mut walk.scratch,
			matrix: B::MATRIX,
			boundary,
		}
		.run(admitted, &operands.wires, &operands.signs, None, backend)
		.map_err(|cause| Fault::bare(cause).finish())?;
		Ok(work)
	}
}

struct Operands {
	angles: Vec<f64>,
	wires: Vec<Wires>,
	signs: Vec<ControlState>,
}

impl Operands {
	fn new<E>(
		width: usize,
		controls: usize,
		angles: usize,
	) -> std::result::Result<Self, RuntimeError<E>> {
		Ok(Self {
			angles: reserve(angles)?,
			wires: reserve(width)?,
			signs: reserve(controls)?,
		})
	}

	fn load(&mut self, call: &BoundInvocation) {
		let symbolic = call.symbolic();
		self.angles.clear();
		self.wires.clear();
		self.signs.clear();
		self.angles.extend(call.arguments().map(|(value, _)| value));
		self.wires.extend(
			symbolic
				.targets()
				.iter()
				.copied()
				.chain(symbolic.controls().iter().copied().map(Control::qubit))
				.map(|wire| Wires {
					base: wire.index(),
					width: 1,
				}),
		);
		self.signs
			.extend(symbolic.controls().iter().copied().map(Control::state));
	}

	fn invocation(&self, call: &BoundInvocation) -> Invocation<'_> {
		let symbolic = call.symbolic();
		Invocation {
			routine: symbolic.identity().1,
			width: NonZeroUsize::MIN,
			power: BoundPower::fixed(symbolic.repeat(), symbolic.is_adjoint()),
			angles: &self.angles,
		}
	}
}

/// The maxima of individually reusable buffers, never a sum over sites.
#[derive(Default)]
pub(in crate::vm) struct Layout {
	caller: caller::Layout,
	quantum: super::Layout,
	width: usize,
	controls: usize,
	angles: usize,
}

impl Layout {
	pub(in crate::vm) fn include(&mut self, other: &Self) {
		self.caller.include(&other.caller);
		self.quantum.include(&other.quantum);
		self.width = self.width.max(other.width);
		self.controls = self.controls.max(other.controls);
		self.angles = self.angles.max(other.angles);
	}
	pub(in crate::vm) fn publication<'a>(
		owner: &crate::ssa::VerifiedRoutineProgram,
		roots: impl Iterator<Item = &'a BoundInvocation>,
		limit: usize,
	) -> Option<Self> {
		let (mut frames, mut width, mut controls, mut angles) = (0, 0, 0, 0);
		for call in roots {
			let symbolic = call.symbolic();
			frames = frames.max(inspect::invocation(symbolic).call_frames());
			controls = controls.max(symbolic.controls().len());
			width = width.max(
				symbolic
					.targets()
					.len()
					.checked_add(symbolic.controls().len())?,
			);
			angles = angles.max(call.arguments().len());
		}
		let quantum = super::Layout::new(
			owner,
			InterpreterLimits {
				call_frames: frames,
				..InterpreterLimits::default()
			},
			controls,
		)?;
		Some(Self {
			caller: caller::Layout::new(owner, frames, limit)?,
			quantum,
			width,
			controls,
			angles,
		})
	}
	pub(in crate::vm) const fn caller(&self) -> &caller::Layout {
		&self.caller
	}
	pub(in crate::vm) fn bytes(&self) -> Option<usize> {
		self.caller
			.bytes()?
			.checked_add(self.quantum.bytes()?)?
			.checked_add(self.width.checked_mul(size_of::<Wires>())?)?
			.checked_add(self.controls.checked_mul(size_of::<ControlState>())?)?
			.checked_add(self.angles.checked_mul(size_of::<f64>())?)
	}
}

pub(in crate::vm) struct Storage {
	caller: caller::Storage,
	scratch: super::Scratch,
	operands: Operands,
}

#[derive(Clone, Copy)]
pub(in crate::vm) enum Admission<'a> {
	Open(InterpreterLimits),
	Checked(&'a caller::Checked),
}

impl Storage {
	pub(in crate::vm) fn new(
		layout: &Layout,
	) -> std::result::Result<Self, RuntimeError<Infallible>> {
		Ok(Self {
			caller: caller::Storage::new(&layout.caller)?,
			scratch: super::Scratch::new(&layout.quantum, layout.controls)?,
			operands: Operands::new(layout.width, layout.controls, layout.angles)?,
		})
	}

	pub(in crate::vm) fn check(
		&mut self,
		index: &mut caller::Index,
		call: &BoundInvocation,
		progress: Progress<'_>,
		limits: InterpreterLimits,
	) -> std::result::Result<caller::Checked, RuntimeError<Infallible>> {
		self.operands.load(call);
		let program = inspect::invocation(call.symbolic()).owner();
		self.caller
			.admit(
				program,
				index,
				limits,
				self.operands.invocation(call),
				progress,
			)
			.map(caller::Admitted::checked)
	}

	pub(in crate::vm) fn run<B: QuantumBackend>(
		&mut self,
		index: &mut caller::Index,
		call: &BoundInvocation,
		prepared: Option<super::PreparedCall<'_>>,
		progress: Progress<'_>,
		admission: Admission<'_>,
		backend: &mut B,
	) -> std::result::Result<usize, RuntimeError<B::Error>> {
		self.operands.load(call);
		let invocation = self.operands.invocation(call);
		let program = inspect::invocation(call.symbolic()).owner();
		let admitted = match admission {
			Admission::Open(limits) => self
				.caller
				.admit(program, index, limits, invocation, progress)?,
			Admission::Checked(checked) => self
				.caller
				.restore(program, index, invocation, checked)
				.map_err(|error| progress.error(RuntimeCause::InvalidVerifiedProgram(error)))?,
		};
		let steps = admitted.steps();
		super::Walk {
			scratch: &mut self.scratch,
			matrix: B::MATRIX,
			boundary: None,
		}
		.run(
			admitted,
			&self.operands.wires,
			&self.operands.signs,
			prepared,
			backend,
		)
		.map_err(|cause| progress.error(cause))?;
		Ok(steps)
	}
}
