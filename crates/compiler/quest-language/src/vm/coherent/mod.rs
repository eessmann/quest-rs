//! Replay an admitted coherent invocation directly into a backend.
//! The enclosing CFG accounts for its own live frames and actuals.
pub(super) mod finite;
mod frame;
#[cfg(test)]
pub(super) mod tests;

use super::{
	Fault, GateRequest, InterpreterLimits, MatrixRequest, QuantumBackend, QuantumControl,
	RuntimeCause, RuntimeError,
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

pub(super) struct Coherent {
	bindings: Bindings,
	scratch: Scratch,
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

struct Walk<'s, B: QuantumBackend, M> {
	scratch: &'s mut Scratch,
	matrix: Option<M>,
	boundary: Option<finite::Boundary<B>>,
}
struct Scratch {
	external: usize,
	stack: Vec<Frame>,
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
		.map_err(|_| RuntimeError::bare(RuntimeCause::Allocation))?;
	Ok(items)
}

// Along an active path every additional control comes from the root's
// formal qubits. A child cannot reuse a control as one of its own inputs.
// The acyclic call graph also keeps all live frames' slots disjoint.
#[derive(Default)]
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

	fn include(&mut self, other: &Self) {
		self.depth = self.depth.max(other.depth);
		self.slots = self.slots.max(other.slots);
		self.width = self.width.max(other.width);
		self.controls = self.controls.max(other.controls);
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
	let storage_bytes = limits.storage_bytes.checked_sub(scratch)?;
	Bindings::storage_bytes(
		program,
		InterpreterLimits {
			storage_bytes,
			..limits
		},
	)?
	.checked_add(scratch)
}

impl Coherent {
	pub fn new<E>(
		program: &VerifiedRoutineProgram,
		limits: InterpreterLimits,
		external: usize,
	) -> std::result::Result<Self, RuntimeError<E>> {
		let layout = Layout::new(program, limits, external)
			.ok_or_else(|| RuntimeError::bare(RuntimeCause::StorageLimit))?;
		// Deduct every live replay buffer before caller admission. Its
		// own scratch is still live during the whole quantum traversal.
		let storage_bytes = layout
			.bytes()
			.and_then(|n| limits.storage_bytes.checked_sub(n))
			.ok_or_else(|| RuntimeError::bare(RuntimeCause::StorageLimit))?;
		let bindings = Bindings::new(
			program,
			InterpreterLimits {
				storage_bytes,
				..limits
			},
		)?;
		Ok(Self {
			bindings,
			scratch: Scratch::new(&layout, external)?,
		})
	}

	pub fn check<E>(
		&mut self,
		invocation: Invocation<'_>,
		progress: Progress<'_>,
		observe: impl FnMut(super::direct::prepared::AdmissionEvent<'_>),
	) -> std::result::Result<usize, RuntimeError<E>> {
		Ok(self
			.bindings
			.admit_observed(invocation, progress, observe)?
			.steps())
	}

	pub fn replay<
		B: QuantumBackend,
		M: Copy + Fn(&mut B, MatrixRequest<'_>) -> std::result::Result<(), B::Error>,
	>(
		&mut self,
		invocation: Invocation<'_>,
		operands: &[Wires],
		signs: &[ControlState],
		prepared: Option<PreparedCall<'_>>,
		backend: &mut B,
		matrix: Option<M>,
	) -> Result<(), B::Error> {
		let replay = self.bindings.resume(invocation).map_err(invalid)?;
		let order =
			invocation
				.power
				.order(invocation.width, replay.nonempty().map_err(invalid)?, true);
		Walk {
			scratch: &mut self.scratch,
			matrix,
			boundary: None,
		}
		.emit((order, replay), operands, signs, prepared, backend)
	}

	pub fn execute<B: QuantumBackend>(
		&mut self,
		invocation: Invocation<'_>,
		progress: Progress<'_>,
		operands: &[Wires],
		signs: &[ControlState],
		prepared: Option<PreparedCall<'_>>,
		backend: &mut B,
	) -> std::result::Result<usize, RuntimeError<B::Error>> {
		let admitted = self.bindings.admit(invocation, progress)?;
		let steps = admitted.steps();
		Walk {
			scratch: &mut self.scratch,
			matrix: B::MATRIX,
			boundary: None,
		}
		.run(admitted, operands, signs, prepared, backend)
		.map_err(|cause| progress.error(cause))?;
		Ok(steps)
	}
}

impl Scratch {
	fn new<E>(layout: &Layout, external: usize) -> std::result::Result<Self, RuntimeError<E>> {
		let mut wires = reserve(layout.slots)?;
		wires.resize(layout.slots, 0);
		Ok(Self {
			external,
			stack: reserve(layout.depth)?,
			wires,
			controls: reserve(layout.controls)?,
			targets: reserve(layout.width)?,
		})
	}
}

impl<
	B: QuantumBackend,
	M: Copy + Fn(&mut B, MatrixRequest<'_>) -> std::result::Result<(), B::Error>,
> Walk<'_, B, M>
{
	fn run<'a>(
		&mut self,
		admitted: Admitted<'_, 'a>,
		operands: &[Wires],
		signs: &[ControlState],
		prepared: Option<PreparedCall<'a>>,
		backend: &mut B,
	) -> Result<(), B::Error> {
		let (broadcast, replay) = admitted.into_replay();
		self.emit(
			(broadcast.order, replay),
			operands,
			signs,
			prepared,
			backend,
		)
	}

	fn emit<'a>(
		&mut self,
		(order, mut replay): (super::repetition::LaneOrder, Replay<'_, 'a>),
		operands: &[Wires],
		signs: &[ControlState],
		prepared: Option<PreparedCall<'a>>,
		backend: &mut B,
	) -> Result<(), B::Error> {
		let (formals, slots) = replay.wire_slots();
		let (actuals, controls) = operands
			.split_at_checked(formals.len())
			.ok_or(invalid("wire arity"))?;
		if controls.len() != signs.len() || controls.len() > self.scratch.external {
			return Err(invalid("control arity"));
		}
		self.scratch.stack.clear();
		for (lane, adjoint, visits) in order.lane_runs() {
			for (&formal, wire) in formals.iter().zip(actuals) {
				*self
					.scratch
					.wires
					.get_mut(formal)
					.ok_or(invalid("wire slot"))? = wire.lane(lane).base;
			}
			self.scratch.controls.clear();
			self.scratch
				.controls
				.extend(
					controls
						.iter()
						.zip(signs)
						.map(|(wire, sign)| QuantumControl {
							qubit: wire.lane(lane).base,
							positive: *sign == ControlState::One,
						}),
				);
			// A child uses disjoint formal slots, and popping the root
			// restores its original control prefix. Replay every visit with
			// those same operands until the broadcast changes lanes.
			for _ in 0..visits {
				self.scratch.stack.push(Frame::new(
					&replay,
					slots,
					0..signs.len(),
					prepared,
					adjoint,
				));
				self.walk(&mut replay, lane, prepared, backend)?;
			}
		}
		Ok(())
	}

	fn walk<'a>(
		&mut self,
		replay: &mut Replay<'_, 'a>,
		lane: usize,
		root: Option<PreparedCall<'a>>,
		backend: &mut B,
	) -> Result<(), B::Error> {
		while let Some(frame) = self.scratch.stack.last_mut() {
			self.scratch.controls.truncate(frame.controls.end);
			let start = frame.controls.start;
			let prepared = root.zip(frame.profile).map(|(call, id)| call.at(id));
			match frame.next(replay).map_err(invalid)? {
				None => {
					self.scratch.stack.pop();
					if !self.scratch.stack.is_empty() {
						replay.leave().map_err(invalid)?;
						if let Some(observe) = self.boundary {
							observe(backend, finite::NestedCall::Leave)
								.map_err(RuntimeCause::Backend)?;
						}
					}
				}
				Some(Event::Phase { index, adjoint }) => {
					let body = replay.body();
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
							.scratch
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
		self.scratch
			.wires
			.get(slot)
			.copied()
			.ok_or(invalid("wire slot"))
	}

	fn explicit<'a, E>(&mut self, site: &Site<'a>) -> Result<&'a [usize], E> {
		let signs = &site.item.modifiers.controls;
		if signs.is_empty() {
			return Ok(site.operands);
		}
		let n = site.operands.len().saturating_sub(signs.len());
		let (targets, controls) = site
			.operands
			.split_at_checked(n)
			.ok_or(invalid("control suffix"))?;
		for (&slot, sign) in controls.iter().zip(signs) {
			self.scratch.controls.push(QuantumControl {
				qubit: self.wire(slot)?,
				positive: *sign == ControlState::One,
			});
		}
		Ok(targets)
	}

	fn enter<'a>(
		&mut self,
		replay: &mut Replay<'_, 'a>,
		site: &Site<'a>,
		child: Child,
		start: usize,
		parent: Option<PreparedCall<'a>>,
		backend: &mut B,
	) -> Result<(), B::Error> {
		let ordinal = child.ordinal();
		let Some(wires) = replay.enter(site.index, ordinal).map_err(invalid)? else {
			return Ok(());
		};
		// Retain the parent's controls while hiding them from the outside
		// of a conjugation. The next sibling sees the original slice.
		let start = if matches!(child, Child::Outside) {
			self.scratch.controls.len()
		} else {
			self.explicit(site)?;
			if let Child::Arm { selector, positive } = child {
				let slot = *site
					.operands
					.get(selector)
					.ok_or(invalid("selector slot"))?;
				self.scratch.controls.push(QuantumControl {
					qubit: self.wire(slot)?,
					positive,
				});
			}
			start
		};
		let (formals, slots) = replay.wire_slots();
		for (&formal, &position) in formals.iter().zip(wires) {
			let slot = *site.operands.get(position).ok_or(invalid("child wire"))?;
			let wire = self.wire(slot)?;
			*self
				.scratch
				.wires
				.get_mut(formal)
				.ok_or(invalid("formal wire"))? = wire;
		}
		if let Some(observe) = self.boundary {
			self.scratch.targets.clear();
			for &formal in formals {
				self.scratch.targets.push(self.wire(formal)?);
			}
			observe(
				backend,
				finite::NestedCall::Enter {
					targets: &self.scratch.targets,
					controls: self
						.scratch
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
		self.scratch.stack.push(Frame::new(
			replay,
			slots,
			start..self.scratch.controls.len(),
			prepared,
			site.adjoint,
		));
		Ok(())
	}

	fn leaf<'a>(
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
			self.scratch.controls.push(QuantumControl {
				qubit: self.wire(slot)?,
				positive: true,
			});
		}
		self.scratch.targets.clear();
		for &slot in targets {
			self.scratch.targets.push(self.wire(slot)?);
		}
		let targets = self.scratch.targets.as_slice();
		let controls = self
			.scratch
			.controls
			.get(start..)
			.ok_or(invalid("leaf controls"))?;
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
