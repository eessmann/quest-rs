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
use std::num::NonZeroUsize;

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
			&Handlers::admit(self.definition.owner())?,
			limits,
			symbolic.controls().len(),
		)?;
		walk.scratch.boundary = boundary;
		let mut angles = reserve(self.call.arguments().len())?;
		angles.extend(self.call.arguments().map(|(value, _)| value));
		let mut wires = reserve(
			symbolic
				.targets()
				.len()
				.saturating_add(symbolic.controls().len()),
		)?;
		wires.extend(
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
		let mut signs = reserve(symbolic.controls().len())?;
		signs.extend(symbolic.controls().iter().copied().map(Control::state));
		let invocation = Invocation {
			routine: self.definition.identity().1,
			width: NonZeroUsize::MIN,
			power: BoundPower::fixed(symbolic.repeat(), symbolic.is_adjoint()),
			angles: &angles,
		};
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
		walk.scratch
			.run(admitted, &wires, &signs, None, backend)
			.map_err(|cause| Fault::bare(cause).finish())?;
		Ok(work)
	}
}
