//! Check every inline body against its own signature and the supplied
//! program. A local proof cannot authorize execution or a native kernel.
mod angle;
mod bindings;
use super::{BlockId, CompileLimits, Context, ControlFlow, SemanticError, resources};
use crate::{
	GateKind,
	classical::{FloatWidth, ScalarType},
	semantic::retained::sum,
	ssa::{
		CoherentInstruction, CoherentOperation as Op, RepeatCount, Routine, RoutineBinding,
		RoutineBody, RoutineId, RoutineKind,
		RoutineKind::{Effectful, Unitary},
		Type,
	},
};
use std::collections::BTreeSet;

type Result<T> = std::result::Result<T, SemanticError>;
const RADIANS: Type = Type::Scalar(ScalarType::Float(FloatWidth::F64));

pub(super) struct LocalRoutines<'a> {
	pub context: Context<'a, RoutineId>,
	pub reachable: BTreeSet<BlockId>,
	pub remaining: CompileLimits,
	pub calls: Vec<Call>,
	pub binding_order: BTreeSet<RoutineId>,
}

// One edge per child reference. Zero repetitions and collisions keep
// their kind, cycle, depth and order obligations without backend work.
pub(super) struct Call {
	pub caller: RoutineId,
	pub callee: RoutineId,
	pub active: bool,
	pub span: Option<crate::SourceSpan>,
}

#[derive(Clone, Copy)]
struct Caller {
	id: RoutineId,
	kind: RoutineKind,
	bindings: Option<BlockId>,
}

struct Verifier<'a> {
	cfg: ControlFlow<'a, RoutineId>,
	calls: Vec<Call>,
	// Which child uses each position in the non-control prefix.
	wires: Vec<u8>,
	angle_scratch: usize,
	binding_order: BTreeSet<RoutineId>,
}

/// Formal slots followed by the instruction operands in definition order.
/// A control-flow routine has no inline operands.
#[derive(Debug)]
pub(super) struct WireSlots(pub Vec<Vec<usize>>);

impl WireSlots {
	pub(super) fn heap(&self) -> Result<usize> {
		let bytes = |count: usize, size| {
			count
				.checked_mul(size)
				.ok_or_else(|| SemanticError::budget("coherent operand storage"))
		};
		let rows = bytes(self.0.capacity(), size_of::<Vec<usize>>())?;
		self.0.iter().try_fold(rows, |n, row| {
			sum([n, bytes(row.capacity(), size_of::<usize>())?])
		})
	}
}

pub(super) fn verify(
	mut cfg: ControlFlow<'_, RoutineId>,
) -> Result<(LocalRoutines<'_>, WireSlots)> {
	let mut slots = resources::reserve(cfg.context.program.rows.len(), &mut cfg.remaining)?;
	let mut edges = bindings::inactive_calls(cfg.context.program.candidate);
	resources::work(edges, &mut cfg.remaining)?;
	let mut width = 0;
	for routine in cfg.context.program.rows {
		let RoutineBody::Coherent(body) = &routine.body else {
			if routine.kind != Effectful {
				return Err(SemanticError::invalid(
					"control flow requires an effectful routine",
				));
			}
			slots.push(Vec::new());
			continue;
		};
		for id in &routine.parameters {
			let slot = cfg
				.context
				.program
				.slots
				.get(id.index())
				.ok_or_else(|| SemanticError::invalid("missing coherent parameter"))?;
			if !matches!(slot.ty, Type::Qubit(1)) && (slot.ty != RADIANS || slot.mutable) {
				return Err(SemanticError::invalid(
					"coherent angles require immutable binary64 parameters",
				));
			}
		}
		slots.push(
			cfg.linear
				.coherent(&routine.parameters, body, &mut cfg.remaining)?,
		);
		for item in &body.instructions {
			let count = match item.operation {
				Op::Call(_) => 1,
				Op::Conjugation { .. } | Op::Select { .. } => 2,
				Op::Matrix { .. } | Op::Fence | Op::Gate { .. } => continue,
			};
			resources::work(count, &mut cfg.remaining).map_err(|error| error.at(item.span))?;
			edges = sum([edges, count])?;
			width = width.max(item.linear_operands.len());
		}
	}
	let mut verifier = Verifier {
		calls: resources::reserve(edges, &mut cfg.remaining)?,
		wires: resources::reserve(width, &mut cfg.remaining)?,
		angle_scratch: 0,
		binding_order: BTreeSet::new(),
		cfg,
	};
	verifier.bindings()?;
	for routine in verifier.cfg.context.program.rows {
		if let RoutineBody::Coherent(body) = &routine.body {
			let caller = Caller {
				id: routine.id,
				kind: routine.kind,
				bindings: body.bindings,
			};
			let mut position = 0;
			for phase in &body.phase {
				if phase.before_instruction < position
					|| phase.before_instruction > body.instructions.len()
				{
					return Err(
						SemanticError::invalid("invalid coherent phase position").at(phase.span)
					);
				}
				position = phase.before_instruction;
				verifier
					.angle(caller, &phase.angle)
					.map_err(|error| error.at(phase.span))?;
			}
			for item in &body.instructions {
				verifier
					.operation(caller, item)
					.map_err(|error| error.at(item.span))?;
			}
		}
	}
	Ok((
		LocalRoutines {
			context: verifier.cfg.context,
			reachable: verifier.cfg.reachable,
			remaining: verifier.cfg.remaining,
			calls: verifier.calls,
			binding_order: verifier.binding_order,
		},
		WireSlots(slots),
	))
}

impl<'a> Verifier<'a> {
	fn operation(&mut self, caller: Caller, item: &'a CoherentInstruction) -> Result<()> {
		let controls = item.modifiers.controls.len();
		let prefix = item
			.linear_operands
			.len()
			.checked_sub(controls)
			.ok_or_else(|| SemanticError::invalid("missing coherent control operands"))?;
		self.wires.clear();
		match &item.operation {
			Op::Gate { gate, angles } => {
				let definition = gate.definition();
				if definition
					.target_count
					.checked_add(definition.intrinsic_controls)
					!= Some(prefix)
					|| definition.parameter_count != angles.len()
				{
					return Err(SemanticError::invalid("coherent gate arity mismatch"));
				}
				if *gate == GateKind::GlobalPhase && controls == 0 {
					return Err(SemanticError::invalid(
						"uncontrolled phase belongs to the routine",
					));
				}
				resources::work(angles.len(), &mut self.cfg.remaining)?;
				for angle in angles {
					self.angle(caller, angle)?;
				}
			}
			Op::Fence => {
				if controls != 0
					|| item.modifiers.adjoint
					|| item.modifiers.repeat != RepeatCount::ONE
				{
					return Err(SemanticError::invalid(
						"an ordering fence takes no modifiers",
					));
				}
			}
			Op::Matrix { .. } => {
				if caller.kind == Unitary {
					return Err(SemanticError::invalid(
						"a unitary routine cannot contain a numerical matrix",
					));
				}
			}
			Op::Call(binding) => {
				self.wires.resize(prefix, 0);
				self.project(caller, item, binding, 1)?;
			}
			Op::Conjugation { outside, middle } => {
				self.wires.resize(prefix, 0);
				if self.project(caller, item, outside, 1)?.kind != Unitary {
					return Err(SemanticError::invalid(
						"conjugation requires an exactly unitary outside",
					));
				}
				self.project(caller, item, middle, 2)?;
			}
			Op::Select {
				selector,
				zero,
				one,
			} => {
				self.wires.resize(prefix, 0);
				// Reserve this position in both projections.
				*self
					.wires
					.get_mut(*selector)
					.ok_or_else(|| SemanticError::invalid("invalid selector position"))? = 3;
				let a = self.project(caller, item, zero, 1)?;
				let b = self.project(caller, item, one, 2)?;
				let slots = self.cfg.context.program.slots;
				let ty = |id: &crate::ssa::SlotId| slots.get(id.index()).map(|slot| &slot.ty);
				if a.parameters.iter().map(ty).ne(b.parameters.iter().map(ty)) {
					return Err(SemanticError::invalid("incompatible select signatures"));
				}
			}
		}
		if self.wires.contains(&0) {
			return Err(SemanticError::invalid("unbound coherent operand"));
		}
		Ok(())
	}

	fn project(
		&mut self,
		caller: Caller,
		item: &'a CoherentInstruction,
		binding: &'a RoutineBinding,
		mask: u8,
	) -> Result<&'a Routine> {
		let program = &self.cfg.context.program;
		let child = program
			.rows
			.get(binding.routine.index())
			.filter(|child| child.id == binding.routine)
			.ok_or_else(|| SemanticError::invalid("unknown or foreign coherent callee"))?;
		if child.kind == Effectful || (caller.kind == Unitary && child.kind != Unitary) {
			return Err(SemanticError::invalid(
				"routine kind does not allow this coherent call",
			));
		}
		if sum([binding.wires.len(), binding.angles.len()])? != child.parameters.len() {
			return Err(SemanticError::invalid("coherent call arity mismatch"));
		}
		resources::work(child.parameters.len(), &mut self.cfg.remaining)?;
		let qubits = child
			.parameters
			.iter()
			.filter(|id| {
				program
					.slots
					.get(id.index())
					.is_some_and(|slot| slot.ty == Type::Qubit(1))
			})
			.count();
		if qubits != binding.wires.len() {
			return Err(SemanticError::invalid("coherent call wire count mismatch"));
		}
		for &position in &binding.wires {
			let used = self
				.wires
				.get_mut(position)
				.ok_or_else(|| SemanticError::invalid("invalid child wire position"))?;
			if *used & mask != 0 {
				return Err(SemanticError::invalid(
					"repeated wire or use of the selector",
				));
			}
			*used |= mask;
		}
		for angle in &binding.angles {
			self.angle(caller, angle)?;
		}
		self.calls.push(Call {
			caller: caller.id,
			callee: binding.routine,
			active: item.modifiers.repeat.get() != 0,
			span: item.span,
		});
		Ok(child)
	}
}
