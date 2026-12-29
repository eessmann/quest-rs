//! A successful check leaves the root's actuals and scalar cells in
//! place. Only a walk from that root can select a child for recomputation.
use super::{Broadcast, Definition, Evaluation, Frame, Op, Session};
use crate::ssa::CoherentBody;
use std::convert::Infallible;

// Only a checked finite site may retain this result. It owns no
// per-path values and does not borrow the reusable cells.
pub(in crate::vm) struct Checked {
	broadcast: Broadcast,
	pub(in crate::vm) steps: usize,
	pub(in crate::vm) limits: super::InterpreterLimits,
}

pub struct Admitted<'b, 'a> {
	replay: Replay<'b, 'a>,
	broadcast: Broadcast,
}
impl<'b, 'a> Admitted<'b, 'a> {
	pub(in crate::vm) const fn checked(self) -> Checked {
		Checked {
			broadcast: self.broadcast,
			steps: self.replay.bindings.steps,
			limits: self.replay.bindings.limits,
		}
	}
	pub const fn program(&self) -> &'a crate::ssa::VerifiedRoutineProgram {
		self.replay.bindings.program
	}
	pub const fn steps(&self) -> usize {
		self.replay.bindings.steps
	}
	pub const fn into_replay(self) -> (Broadcast, Replay<'b, 'a>) {
		(self.broadcast, self.replay)
	}
}

// Keep the active view only while traversing a checked call. Reusable
// frames store coordinates, so no borrow survives the call or a switch
// to another publication.
#[derive(Clone, Copy)]
struct Active<'a> {
	body: &'a CoherentBody,
	formals: &'a [usize],
	slots: &'a [usize],
}
impl<'a> Active<'a> {
	fn new(
		program: &'a crate::ssa::VerifiedRoutineProgram,
		id: crate::ssa::RoutineId,
		body: &'a CoherentBody,
	) -> Result<Self> {
		let width = body.linear_arguments.len().saturating_sub(1);
		let (formals, slots) = program
			.coherent_slots(id)
			.and_then(|slots| slots.split_at_checked(width))
			.ok_or("missing formal qubits")?;
		Ok(Self {
			body,
			formals,
			slots,
		})
	}
}

// Errors on this side denote an inconsistent walker, never another
// program failure. Replay cannot supply other captures or arguments.
pub struct Replay<'b, 'a> {
	bindings: Session<'b, 'a>,
	active: Active<'a>,
}
type Result<T> = std::result::Result<T, &'static str>;
impl<'a> Replay<'_, 'a> {
	pub const fn wire_slots(&self) -> (&'a [usize], &'a [usize]) {
		(self.active.formals, self.active.slots)
	}
	pub(in crate::vm) fn nonempty(&self) -> Result<bool> {
		let root = self.bindings.stack.first().ok_or("missing root")?;
		self.bindings
			.nonempty
			.get(root.id.index())
			.copied()
			.ok_or("root activity")
	}
	pub const fn body(&self) -> &'a CoherentBody {
		self.active.body
	}
	// Check before looping over any fixed repetition. An empty child
	// still participates in admission, even if its parent repeats it.
	pub fn has_work(&self, position: usize) -> Result<bool> {
		let item = self
			.body()
			.instructions
			.get(position)
			.ok_or("instruction index")?;
		if item.modifiers.repeat.get() == 0 {
			return Ok(false);
		}
		match &item.operation {
			Op::Fence => Ok(false),
			Op::Gate { .. } | Op::Matrix { .. } => Ok(true),
			operation => {
				for (ordinal, _) in operation.bindings().enumerate() {
					if self.child_has_work(position, ordinal)? {
						return Ok(true);
					}
				}
				Ok(false)
			}
		}
	}

	// A nonempty wrapper can contain a completely empty arm.
	fn child(
		&self,
		position: usize,
		ordinal: usize,
	) -> Result<Option<&'a crate::ssa::RoutineBinding>> {
		let item = self
			.body()
			.instructions
			.get(position)
			.ok_or("instruction index")?;
		let child = item
			.operation
			.bindings()
			.nth(ordinal)
			.ok_or("missing child")?;
		let active = item.modifiers.repeat.get() != 0
			&& *self
				.bindings
				.nonempty
				.get(child.routine.index())
				.ok_or("missing child")?;
		Ok(active.then_some(child))
	}

	pub fn child_has_work(&self, position: usize, ordinal: usize) -> Result<bool> {
		Ok(self.child(position, ordinal)?.is_some())
	}

	// Return the wires of the same binding that supplied the angles.
	pub fn enter(&mut self, position: usize, ordinal: usize) -> Result<Option<&'a [usize]>> {
		let Some(binding) = self.child(position, ordinal)? else {
			return Ok(None);
		};
		self.bindings
			.bind_child::<Infallible>(binding, Evaluation::Replay, &mut |_| {})
			.map_err(|_| "admitted child arguments changed")?;
		self.active = self.bindings.recompute(binding.routine)?;
		Ok(Some(&binding.wires))
	}
	pub fn leave(&mut self) -> Result<()> {
		if self.bindings.stack.len() <= 1 {
			return Err("cannot leave the admitted root");
		}
		self.bindings.stack.pop();
		self.active = self.bindings.active()?;
		Ok(())
	}
	pub fn matrix(&self, capture: usize) -> Result<&'a crate::NumericalOperator> {
		let Some(crate::QuantumPayload::Matrix { matrix, .. }) =
			self.bindings.program.captures().quantum.get(&capture)
		else {
			return Err("missing admitted matrix");
		};
		Ok(matrix)
	}

	pub fn phase(&self, position: usize) -> Result<f64> {
		let term = self.body().phase.get(position).ok_or("phase index")?;
		self.bindings
			.scalars
			.angle::<Infallible>(&term.angle, Evaluation::Replay)
			.map_err(|_| "admitted phase changed")
	}
	pub fn gate_argument(&self, position: usize, index: usize) -> Result<f64> {
		let item = self
			.body()
			.instructions
			.get(position)
			.ok_or("instruction index")?;
		let Op::Gate { angles, .. } = &item.operation else {
			return Err("expected gate");
		};
		let angle = angles.get(index).ok_or("gate argument index")?;
		self.bindings
			.scalars
			.angle::<Infallible>(angle, Evaluation::Replay)
			.map_err(|_| "admitted angle changed")
	}
}

impl<'b, 'a> Session<'b, 'a> {
	pub(super) fn finish(self, broadcast: Broadcast) -> Result<Admitted<'b, 'a>> {
		let active = self.active()?;
		Ok(Admitted {
			replay: Replay {
				bindings: self,
				active,
			},
			broadcast,
		})
	}
	fn active(&self) -> Result<Active<'a>> {
		let id = self.stack.last().ok_or("no active binding")?.id;
		let def = Definition::new::<Infallible>(self.program.program(), id)
			.map_err(|_| "missing admitted body")?;
		Active::new(self.program, id, def.body)
	}
	fn recompute(&mut self, id: crate::ssa::RoutineId) -> Result<Active<'a>> {
		let def = Definition::new::<Infallible>(self.program.program(), id)
			.map_err(|_| "missing admitted child")?;
		for item in 0..def.instructions.len() {
			self.scalars
				.evaluate::<Infallible>(def.instructions, item)
				.map_err(|_| "admitted scalar inputs changed")?;
		}
		self.stack.push(Frame::new(id, false, 1, false));
		Active::new(self.program, id, def.body)
	}
	pub(super) fn restore(
		mut self,
		call: super::Invocation<'_>,
		checked: &Checked,
	) -> Result<Admitted<'b, 'a>> {
		self.steps = checked.steps;
		Ok(Admitted {
			replay: self.resume(call)?,
			broadcast: checked.broadcast,
		})
	}

	pub(super) fn resume(mut self, call: super::Invocation<'_>) -> Result<Replay<'b, 'a>> {
		self.bind_root::<Infallible>(call)
			.map_err(|_| "admitted root arguments changed")?;
		let active = self.recompute(call.routine)?;
		Ok(Replay {
			bindings: self,
			active,
		})
	}
}
