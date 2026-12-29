//! Reservations depend on definitions and live depth. Neither the
//! chosen edges nor the repeated procedure counts enter this plan.
use super::{
	Cursor, Frame, InterpreterLimits, K, Procedure, Registers, Runnable, RuntimeCause, State,
	Wires,
	dispatch::Lane,
	slot_width,
	storage::{self, ClassicalLayout, bytes, reserve, sum},
};
use crate::{
	ssa::{CallArgument, Check, LinearId, RoutineBody},
	vm::{Address, QuantumControl, RuntimeContext, storage::output_storage_inner},
};

pub(super) struct Workspace {
	pub frame: Frame,
	pub registers: Registers,
	pub stack: Vec<(Cursor, Procedure)>,
	pub scratch: Scratch,
	pub allocation: Vec<Wires>,
	pub allocated_qubits: usize,
	pub state: State,
}

pub(super) struct Scratch {
	pub operands: Operands,
	pub wires: WireBuffer,
	pub references: Vec<Address>,
	pub angles: Vec<f64>,
	pub lane: Lane,
}

#[derive(Default)]
pub(super) struct Capacity {
	pub frames: usize,
	pub external: usize,
	classical: ClassicalLayout,
	records: usize,
	assertion: usize,
	operands: usize,
	wires: usize,
	references: usize,
	angles: usize,
	targets: usize,
	controls: usize,
}

impl Capacity {
	pub fn plan(run: Runnable<'_>, frames: usize) -> Option<Self> {
		let program = run.verified.program();
		let qubits = program
			.slots
			.iter()
			.try_fold(0usize, |n, slot| n.checked_add(slot_width(slot)))?;
		let mut plan = Self {
			frames,
			classical: ClassicalLayout::new(&program.slots, &program.blocks)?,
			..Self::default()
		};
		let mut largest = 0;
		let mut total = 0usize;
		for block in &program.blocks {
			let records = Registers::words(block)?;
			plan.operands = plan
				.operands
				.max(block.linear_outputs.len().saturating_sub(1));
			for item in &block.instructions {
				let count = item.linear_operands.len();
				match &item.kind {
					K::CheckedTake { checks } => {
						let selected = item.linear_results.len().checked_sub(count)?;
						plan.wires = plan.wires.max(selected.checked_mul(2)?);
						plan.references = plan.references.max(
							checks
								.iter()
								.filter(|check| matches!(check, Check::Reference(_)))
								.count(),
						);
					}
					K::Gate {
						gate, modifiers, ..
					} => {
						let controls = modifiers
							.controls
							.len()
							.checked_add(gate.definition().intrinsic_controls)?;
						plan.wires = plan.wires.max(count.checked_mul(2)?);
						plan.controls = plan.controls.max(controls);
						plan.targets = plan.targets.max(count.checked_sub(controls)?);
					}
					K::Call {
						arguments,
						region,
						modifiers,
						..
					} => {
						plan.operands = plan.operands.max(count);
						plan.external = plan.external.max(modifiers.controls.len());
						if matches!(program.routine(*region)?.body, RoutineBody::Coherent(_)) {
							plan.angles = plan.angles.max(
								arguments
									.iter()
									.filter(|arg| matches!(arg, CallArgument::Value(_)))
									.count(),
							);
						}
					}
					K::Assert { message, .. } => plan.assertion = plan.assertion.max(message.len()),
					K::Barrier { all: false } => plan.wires = plan.wires.max(qubits),
					K::Payload { .. } => {
						plan.wires = plan.wires.max(count);
						plan.controls = plan.controls.max(count);
					}
					_ => {}
				}
			}
			largest = largest.max(records);
			total = total.checked_add(records)?;
		}
		plan.records = total.min(largest.checked_mul(frames)?);
		Some(plan)
	}

	// Successful admission retains the output across replay. A backend
	// failure can then require an owned context and source location too.
	pub fn failure(&self) -> Option<usize> {
		bytes::<RuntimeContext>(self.frames)?.checked_add(size_of::<crate::SourceSpan>())
	}

	// Capacities may peak in different blocks. They are nevertheless
	// reserved together. In-place sorting needs no heap allocation.
	// On failure the original context can coexist with the owned error.
	pub fn peak(&self, run: Runnable<'_>) -> Option<usize> {
		let slots = &run.verified.program().slots;
		let scratch = sum([
			bytes::<Wires>(self.operands)?,
			bytes::<usize>(self.wires)?,
			bytes::<Address>(self.references)?,
			bytes::<f64>(self.angles)?,
			bytes::<usize>(self.targets)?,
			bytes::<QuantumControl>(self.controls)?,
		])?;
		let failure = self.failure()?;
		// Assertion messages claim scratch only after Scratch::release.
		let finish = scratch
			.checked_add(output_storage_inner(slots)?.max(failure))?
			.max(failure.checked_add(self.assertion)?);
		sum([
			self.classical.bytes()?,
			bytes::<usize>(self.records)?,
			bytes::<Wires>(slots.len())?,
			bytes::<RuntimeContext>(self.frames)?,
			bytes::<(Cursor, Procedure)>(self.frames.saturating_sub(1))?,
			finish,
		])
	}
}

impl Workspace {
	pub fn new<E>(
		run: Runnable<'_>,
		limits: InterpreterLimits,
		plan: &Capacity,
	) -> Result<Self, RuntimeCause<E>> {
		let table = run.verified.program();
		let mut allocated_qubits = 0usize;
		let mut allocation = reserve(table.slots.len())?;
		for slot in &table.slots {
			let width = slot_width(slot);
			allocation.push(Wires {
				base: allocated_qubits,
				width,
			});
			allocated_qubits = allocated_qubits
				.checked_add(width)
				.ok_or(RuntimeCause::StorageLimit)?;
		}
		Ok(Self {
			frame: storage::cells(&table.slots, &table.blocks, &plan.classical)?,
			registers: Registers::reserve(plan.records)?,
			stack: reserve(plan.frames.saturating_sub(1))?,
			scratch: Scratch {
				operands: Operands(reserve(plan.operands)?),
				wires: WireBuffer(reserve(plan.wires)?),
				references: reserve(plan.references)?,
				angles: reserve(plan.angles)?,
				lane: Lane::reserve(plan.controls, plan.targets)
					.map_err(|_| RuntimeCause::Allocation)?,
			},
			allocation,
			allocated_qubits,
			state: State {
				limits,
				context: reserve(plan.frames)?,
				location: None,
				steps: 0,
				completed_measurements: 0,
				completed_resets: 0,
			},
		})
	}
}

pub(super) struct Operands(pub Vec<Wires>);
impl Operands {
	pub fn resolve<E>(
		&mut self,
		registers: &Registers,
		ids: &[LinearId],
	) -> Result<&[Wires], RuntimeCause<E>> {
		self.0.clear();
		for &id in ids {
			self.0.push(registers.get(id)?);
		}
		Ok(&self.0)
	}
}

/// A barrier or a raw payload needs a list of individual wire indices.
/// Builtins and checked takes use the same space for (base, width) pairs.
pub(super) struct WireBuffer(pub Vec<usize>);

impl WireBuffer {
	pub fn push(&mut self, wires: Wires) {
		self.0.extend([wires.base, wires.width]);
	}
	pub fn intervals(&self) -> impl ExactSizeIterator<Item = Wires> {
		self.0
			.as_chunks::<2>()
			.0
			.iter()
			.map(|&[base, width]| Wires { base, width })
	}
}
