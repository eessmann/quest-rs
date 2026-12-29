//! Bind selected operations to actual wires at the point of execution.
//! A window is local to one basic block and cannot span a call or edge.
mod closed;
use super::Selected;
use crate::{ControlState, Operation, TargetSnapshotId};
use quest_language::vm::{
	self, GateRequest, InterpreterLimits, QuantumBackend, QuantumControl, RunInputs, RunOutput,
	RuntimeCause, RuntimeError, direct,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PhysicalId {
	pub target: TargetSnapshotId,
	pub window: usize,
	pub operation: usize,
}

#[derive(Debug, Clone, Copy)]
pub struct Physical<'a> {
	pub id: PhysicalId,
	pub operation: &'a Operation,
}

#[derive(Debug, Clone, Copy)]
pub struct Visit<'a> {
	pub physical: Physical<'a>,
	pub controls: &'a [QuantumControl],
	pub targets: &'a [usize],
}

type Handler<B> = fn(&mut B, Visit<'_>) -> Result<(), <B as QuantumBackend>::Error>;

fn refusal<E>(cause: RuntimeCause<E>) -> RuntimeError<E> {
	RuntimeError {
		cause,
		block: None,
		instruction: None,
		span: None,
		completed_measurements: 0,
		completed_resets: 0,
		context: Box::default(),
	}
}

const fn invalid<E>() -> RuntimeCause<E> {
	RuntimeCause::InvalidVerifiedProgram("target selection")
}

const fn wire_bytes(width: usize) -> Option<usize> {
	width.checked_mul(size_of::<(usize, usize, QuantumControl)>())
}

pub(super) fn remaining(bytes: usize, width: usize) -> Option<usize> {
	bytes.checked_sub(wire_bytes(width)?)
}

impl Selected {
	const fn operation<'a>(
		&self,
		window: usize,
		index: usize,
		operation: &'a Operation,
	) -> Physical<'a> {
		Physical {
			id: PhysicalId {
				target: self.checked.id(),
				window,
				operation: index,
			},
			operation,
		}
	}

	/// Native preparation and replay share these exact operations and IDs.
	pub fn physical(&self) -> impl Iterator<Item = Physical<'_>> {
		self.physical_if(|_| true)
	}

	fn physical_if(
		&self,
		include: impl Fn(&[crate::StructuredOccurrence]) -> bool,
	) -> impl Iterator<Item = Physical<'_>> {
		self.checked
			.reachable_windows()
			.filter(move |(_, window)| include(window.inputs()))
			.flat_map(move |(ordinal, window)| {
				window
					.operations()
					.enumerate()
					.map(move |(index, op)| self.operation(ordinal, index, op))
			})
	}

	pub fn run<B: QuantumBackend>(
		&self,
		backend: &mut B,
		inputs: &RunInputs,
		limits: InterpreterLimits,
		handler: Option<Handler<B>>,
	) -> Result<RunOutput, RuntimeError<B::Error>> {
		let owner = self.checked.execution().verified();
		let runnable = owner.runnable().ok_or_else(|| refusal(invalid()))?;
		let Some(width) = self.dispatch.width else {
			return direct::run_prepared(runnable, self.dispatch(), backend, inputs, limits);
		};
		let inputs = runnable.admit(inputs)?;
		let apply = handler
			.ok_or_else(|| refusal(RuntimeCause::Unsupported("target operation handler")))?;
		let storage_bytes = remaining(limits.storage_bytes, width)
			.ok_or_else(|| refusal(RuntimeCause::StorageLimit))?;
		let mut products = Products {
			apply,
			scratch: Wires::reserve(width)?,
		};
		direct::run_projected(
			runnable,
			self.dispatch(),
			backend,
			&inputs,
			InterpreterLimits {
				storage_bytes,
				..limits
			},
			|backend, block, index, request| products.deliver(self, backend, block, index, request),
		)
	}
}

struct Products<H> {
	apply: H,
	scratch: Wires,
}

impl<H> Products<H> {
	fn deliver<B: QuantumBackend>(
		&mut self,
		selected: &Selected,
		backend: &mut B,
		block: quest_language::ssa::BlockId,
		index: usize,
		request: GateRequest<'_>,
	) -> Result<(), RuntimeCause<B::Error>>
	where
		H: Fn(&mut B, Visit<'_>) -> Result<(), B::Error>,
	{
		let owner = selected.checked.execution().verified();
		let handle = owner.block_handle(block).ok_or_else(invalid)?;
		let Some(site) = selected
			.checked
			.site(handle, index)
			.map_err(|_| invalid())?
		else {
			return backend.apply_gate(request).map_err(RuntimeCause::Backend);
		};
		self.scratch.bind(site.operands, request)?;
		if let Some(window) = site.emission {
			for (index, op) in window.operations().enumerate() {
				let physical = selected.operation(site.ordinal, index, op);
				(self.apply)(backend, self.scratch.visit(physical)?)
					.map_err(RuntimeCause::Backend)?;
			}
		}
		Ok(())
	}
}

// Every operand of the interface is bound on each visit before emission.
// The independent window witness excludes overlapping or partial visits.
struct Wires {
	actual: Vec<usize>,
	targets: Vec<usize>,
	controls: Vec<QuantumControl>,
}

impl Wires {
	fn reserve<E>(width: usize) -> Result<Self, RuntimeError<E>> {
		let allocation = |_| refusal(RuntimeCause::Allocation);
		let mut actual = Vec::new();
		actual.try_reserve_exact(width).map_err(allocation)?;
		actual.resize(width, 0);
		let mut targets = Vec::new();
		targets.try_reserve_exact(width).map_err(allocation)?;
		let mut controls = Vec::new();
		controls.try_reserve_exact(width).map_err(allocation)?;
		Ok(Self {
			actual,
			targets,
			controls,
		})
	}

	fn bind<E>(
		&mut self,
		binding: &[usize],
		request: GateRequest<'_>,
	) -> Result<(), RuntimeCause<E>> {
		let wires = request
			.controls
			.iter()
			.map(|control| control.qubit)
			.chain(request.targets.iter().copied());
		for (&index, wire) in binding.iter().zip(wires) {
			*self.actual.get_mut(index).ok_or_else(invalid)? = wire;
		}
		Ok(())
	}

	fn visit<'a, E>(&'a mut self, physical: Physical<'a>) -> Result<Visit<'a>, RuntimeCause<E>> {
		let operands = physical.operation.operands();
		let actual =
			|wire: crate::QubitId| self.actual.get(wire.index()).copied().ok_or_else(invalid);
		self.targets.clear();
		for &target in operands.targets() {
			self.targets.push(actual(target)?);
		}
		self.controls.clear();
		for control in operands.controls() {
			self.controls.push(vm::QuantumControl {
				qubit: actual(control.qubit())?,
				positive: control.state() == ControlState::One,
			});
		}
		Ok(Visit {
			physical,
			targets: &self.targets,
			controls: &self.controls,
		})
	}
}
