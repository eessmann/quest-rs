//! Replay an admitted coherent invocation directly into a backend.
//! The enclosing CFG accounts for its own live frames and actuals.
pub(super) mod finite;
mod frame;
#[cfg(test)]
pub(super) mod tests;

use super::{
	Fault, GateRequest, InterpreterLimits, MatrixHandler, MatrixRequest, QuantumBackend,
	QuantumControl, RuntimeCause, RuntimeError,
	caller::{Admitted, Bindings, Invocation, Progress, Replay},
	direct::prepared::PreparedCall,
	execution::Wires,
};
use crate::{
	GateKind,
	quantum::ControlState,
	ssa::{CoherentOperation as Op, RoutineBody, VerifiedRoutineProgram},
};
use frame::{Child, Event, Frame, Site};

pub(super) struct Coherent<'a, B: QuantumBackend> {
	bindings: Bindings<'a>,
	scratch: Scratch<'a, B>,
}

fn dispatch<B: QuantumBackend>(
	backend: &mut B,
	lane: Option<super::DispatchId>,
	request: GateRequest<'_>,
) -> Result<(), B::Error> {
	match lane {
		Some(id) => backend.apply_prepared_gate(id, request),
		None => backend.apply_gate(request),
	}
	.map_err(RuntimeCause::Backend)
}

struct Scratch<'a, B: QuantumBackend> {
	matrix: Option<MatrixHandler<B>>,
	boundary: Option<finite::Boundary<B>>,
	external: usize,
	stack: Vec<Frame<'a>>,
	wires: Vec<usize>,
	controls: Vec<QuantumControl>,
	targets: Vec<usize>,
}

type Result<T, E> = std::result::Result<T, RuntimeCause<E>>;
use RuntimeCause::InvalidVerifiedProgram as invalid;

fn reserve<T, E>(count: usize) -> std::result::Result<Vec<T>, RuntimeError<E>> {
	let mut items = Vec::new();
	items
		.try_reserve_exact(count)
		.map_err(|_| Fault::bare(RuntimeCause::Allocation).finish())?;
	Ok(items)
}

// Along an active path every additional control comes from the root's
// formal qubits. A child cannot reuse a control as one of its own inputs.
// The acyclic call graph also keeps all live frames' slots disjoint.
struct Layout {
	depth: usize,
	slots: usize,
	width: usize,
	controls: usize,
}

impl Layout {
	fn new(
		program: &VerifiedRoutineProgram,
		limits: InterpreterLimits,
		external: usize,
	) -> Option<Self> {
		let table = program.program();
		let width = table
			.routines
			.iter()
			.filter_map(|row| match &row.body {
				RoutineBody::Coherent(body) => body.linear_arguments.len().checked_sub(1),
				RoutineBody::ControlFlow { .. } => None,
			})
			.max()
			.unwrap_or(0);
		Some(Self {
			depth: limits.call_frames.min(table.routines.len()),
			slots: table.slots.len(),
			width,
			controls: width.checked_add(external)?,
		})
	}

	fn bytes(&self) -> Option<usize> {
		self.depth
			.checked_mul(size_of::<Frame>())?
			.checked_add(
				self.slots
					.checked_add(self.width)?
					.checked_mul(size_of::<usize>())?,
			)?
			.checked_add(self.controls.checked_mul(size_of::<QuantumControl>())?)
	}
}

pub(super) fn storage_bytes(
	program: &VerifiedRoutineProgram,
	limits: InterpreterLimits,
	external: usize,
) -> Option<usize> {
	let scratch = Layout::new(program, limits, external)?.bytes()?;
	Bindings::storage_bytes(program, limits)?.checked_add(scratch)
}

impl<'a, B: QuantumBackend> Coherent<'a, B> {
	pub fn new(
		handlers: &super::interface::Handlers<'a, B>,
		limits: InterpreterLimits,
		external: usize,
	) -> std::result::Result<Self, RuntimeError<B::Error>> {
		let program = handlers.program;
		let layout = Layout::new(program, limits, external)
			.ok_or_else(|| Fault::bare(RuntimeCause::StorageLimit).finish())?;
		// Deduct every live replay buffer before caller admission. Its
		// own scratch is still live during the whole quantum traversal.
		let storage_bytes = layout
			.bytes()
			.and_then(|n| limits.storage_bytes.checked_sub(n))
			.ok_or_else(|| Fault::bare(RuntimeCause::StorageLimit).finish())?;
		let bindings = Bindings::new(
			program,
			InterpreterLimits {
				storage_bytes,
				..limits
			},
		)?;
		let mut wires = reserve(layout.slots)?;
		wires.resize(layout.slots, 0);
		Ok(Self {
			bindings,
			scratch: Scratch {
				matrix: handlers.matrix,
				boundary: None,
				external,
				stack: reserve(layout.depth)?,
				wires,
				controls: reserve(layout.controls)?,
				targets: reserve(layout.width)?,
			},
		})
	}

	pub fn execute(
		&mut self,
		invocation: Invocation<'_>,
		progress: Progress<'_>,
		operands: &[Wires],
		signs: &[ControlState],
		prepared: Option<PreparedCall<'a>>,
		backend: &mut B,
	) -> std::result::Result<usize, RuntimeError<B::Error>> {
		let admitted = self.bindings.admit(invocation, progress)?;
		let steps = admitted.steps();
		self.scratch
			.run(admitted, operands, signs, prepared, backend)
			.map_err(|cause| RuntimeError {
				cause,
				block: progress.context.last().map(|ctx| ctx.block),
				instruction: progress.context.last().map(|_| progress.instruction),
				span: progress.span.map(Box::new),
				context: progress.context.into(),
				completed_measurements: progress.completed_measurements,
				completed_resets: progress.completed_resets,
			})?;
		Ok(steps)
	}
}

impl<'a, B: QuantumBackend> Scratch<'a, B> {
	fn run(
		&mut self,
		admitted: Admitted<'_, 'a>,
		operands: &[Wires],
		signs: &[ControlState],
		prepared: Option<PreparedCall<'a>>,
		backend: &mut B,
	) -> Result<(), B::Error> {
		let (broadcast, mut replay) = admitted.into_replay();
		let (formals, slots) = replay.wire_slots().map_err(invalid)?;
		let (actuals, controls) = operands
			.split_at_checked(formals.len())
			.ok_or(invalid("wire arity"))?;
		if controls.len() != signs.len() || controls.len() > self.external {
			return Err(invalid("control arity"));
		}
		self.stack.clear();
		for (lane, adjoint) in broadcast.lanes() {
			for (&formal, wire) in formals.iter().zip(actuals) {
				*self.wires.get_mut(formal).ok_or(invalid("wire slot"))? = wire.lane(lane).base;
			}
			self.controls.clear();
			self.controls.extend(
				controls
					.iter()
					.zip(signs)
					.map(|(wire, sign)| QuantumControl {
						qubit: wire.lane(lane).base,
						positive: *sign == ControlState::One,
					}),
			);
			self.stack.push(
				Frame::new(&replay, slots, 0..signs.len(), prepared, adjoint).map_err(invalid)?,
			);
			self.walk(&mut replay, lane, backend)?;
		}
		Ok(())
	}

	fn walk(
		&mut self,
		replay: &mut Replay<'_, 'a>,
		lane: usize,
		backend: &mut B,
	) -> Result<(), B::Error> {
		while let Some(frame) = self.stack.last_mut() {
			self.controls.truncate(frame.controls.end);
			let start = frame.controls.start;
			let prepared = frame.prepared;
			match frame.next(replay).map_err(invalid)? {
				None => {
					self.stack.pop();
					if !self.stack.is_empty() {
						replay.leave().map_err(invalid)?;
						if let Some(observe) = self.boundary {
							observe(backend, finite::NestedCall::Leave)
								.map_err(RuntimeCause::Backend)?;
						}
					}
				}
				Some(Event::Phase { index, adjoint }) => {
					let body = replay.body().map_err(invalid)?;
					let term = body.phase.get(index).ok_or(invalid("phase index"))?;
					if term.repeat.get() == 0 {
						continue;
					}
					let angle = replay.phase(index).map_err(invalid)?;
					let request = GateRequest {
						gate: GateKind::GlobalPhase,
						parameters: &[angle],
						targets: &[],
						controls: self
							.controls
							.get(start..)
							.ok_or(invalid("phase controls"))?,
						inverse: adjoint,
					};
					let lane = prepared
						.map(|call| call.lane(body.instructions.len().saturating_add(index), lane));
					for _ in 0..term.repeat.get() {
						dispatch(backend, lane, request)?;
					}
				}
				Some(Event::Leaf(site)) => self.leaf(
					replay,
					&site,
					start,
					prepared.map(|call| call.lane(site.index, lane)),
					backend,
				)?,
				Some(Event::Child(site, child)) => {
					self.enter(replay, &site, child, start, prepared, backend)?;
				}
			}
		}
		Ok(())
	}

	fn wire<E>(&self, slot: usize) -> Result<usize, E> {
		self.wires.get(slot).copied().ok_or(invalid("wire slot"))
	}

	fn explicit<E>(&mut self, site: &Site<'a>) -> Result<&'a [usize], E> {
		let signs = &site.item.modifiers.controls;
		let n = site.operands.len().saturating_sub(signs.len());
		let (targets, controls) = site
			.operands
			.split_at_checked(n)
			.ok_or(invalid("control suffix"))?;
		for (&slot, sign) in controls.iter().zip(signs) {
			self.controls.push(QuantumControl {
				qubit: self.wire(slot)?,
				positive: *sign == ControlState::One,
			});
		}
		Ok(targets)
	}

	fn enter(
		&mut self,
		replay: &mut Replay<'_, 'a>,
		site: &Site<'a>,
		child: Child,
		start: usize,
		parent: Option<PreparedCall<'a>>,
		backend: &mut B,
	) -> Result<(), B::Error> {
		let ordinal = child.ordinal();
		if !replay
			.child_has_work(site.index, ordinal)
			.map_err(invalid)?
		{
			return Ok(());
		}
		// Retain the parent's controls while hiding them from the outside
		// of a conjugation. The next sibling sees the original slice.
		let start = if matches!(child, Child::Outside) {
			self.controls.len()
		} else {
			self.explicit(site)?;
			if let Child::Arm { selector, positive } = child {
				let slot = *site
					.operands
					.get(selector)
					.ok_or(invalid("selector slot"))?;
				self.controls.push(QuantumControl {
					qubit: self.wire(slot)?,
					positive,
				});
			}
			start
		};
		let binding = site
			.item
			.operation
			.bindings()
			.nth(ordinal)
			.ok_or(invalid("child"))?;
		replay.enter(site.index, ordinal).map_err(invalid)?;
		let (formals, slots) = replay.wire_slots().map_err(invalid)?;
		for (&formal, &position) in formals.iter().zip(&binding.wires) {
			let slot = *site.operands.get(position).ok_or(invalid("child wire"))?;
			let wire = self.wire(slot)?;
			*self.wires.get_mut(formal).ok_or(invalid("formal wire"))? = wire;
		}
		if let Some(observe) = self.boundary {
			self.targets.clear();
			for &formal in formals {
				self.targets.push(self.wire(formal)?);
			}
			observe(
				backend,
				finite::NestedCall::Enter {
					targets: &self.targets,
					controls: self
						.controls
						.get(start..)
						.ok_or(invalid("child controls"))?,
					adjoint: site.adjoint,
				},
			)
			.map_err(RuntimeCause::Backend)?;
		}
		let prepared = parent
			.map(|p| p.child(site.index, ordinal))
			.transpose()
			.map_err(invalid)?;
		self.stack.push(
			Frame::new(
				replay,
				slots,
				start..self.controls.len(),
				prepared,
				site.adjoint,
			)
			.map_err(invalid)?,
		);
		Ok(())
	}

	fn leaf(
		&mut self,
		replay: &Replay<'_, 'a>,
		site: &Site<'a>,
		start: usize,
		lane: Option<super::DispatchId>,
		backend: &mut B,
	) -> Result<(), B::Error> {
		let prefix = self.explicit(site)?;
		let intrinsic = match site.item.operation {
			Op::Gate { gate, .. } => gate.definition().intrinsic_controls,
			_ => 0,
		};
		let (intrinsic, targets) = prefix
			.split_at_checked(intrinsic)
			.ok_or(invalid("intrinsic controls"))?;
		for &slot in intrinsic {
			self.controls.push(QuantumControl {
				qubit: self.wire(slot)?,
				positive: true,
			});
		}
		self.targets.clear();
		for &slot in targets {
			self.targets.push(self.wire(slot)?);
		}
		let targets = self.targets.as_slice();
		let controls = self.controls.get(start..).ok_or(invalid("leaf controls"))?;
		let repeat = site.item.modifiers.repeat.get();
		match &site.item.operation {
			Op::Matrix { capture, .. } => {
				let apply = self
					.matrix
					.ok_or(invalid("matrix handler was not admitted"))?;
				let request = MatrixRequest {
					capture: *capture,
					matrix: replay.matrix(*capture).map_err(invalid)?,
					targets,
					controls,
					adjoint: site.adjoint,
				};
				for _ in 0..repeat {
					apply(backend, request).map_err(RuntimeCause::Backend)?;
				}
			}
			Op::Gate { gate, angles } => {
				let mut parameters = [0.0; GateKind::U.definition().parameter_count];
				let parameters = parameters
					.get_mut(..angles.len())
					.ok_or(invalid("gate parameters"))?;
				for (i, angle) in parameters.iter_mut().enumerate() {
					*angle = replay.gate_argument(site.index, i).map_err(invalid)?;
				}
				let request = GateRequest {
					gate: *gate,
					parameters,
					targets,
					controls,
					inverse: site.adjoint,
				};
				for _ in 0..repeat {
					dispatch(backend, lane, request)?;
				}
			}
			_ => return Err(invalid("expected a coherent leaf")),
		}
		Ok(())
	}
}
