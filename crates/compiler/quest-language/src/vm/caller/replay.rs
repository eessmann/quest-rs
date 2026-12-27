//! A successful check leaves the root's actuals and scalar cells in
//! place. Only a walk from that root can select a child for recomputation.
use super::{Bindings, Broadcast, Evaluation, Frame, Op};
use crate::ssa::CoherentBody;
use std::convert::Infallible;

pub struct Admitted<'b, 'a> {
	pub(super) bindings: &'b mut Bindings<'a>,
	pub(super) broadcast: Broadcast,
}
impl<'b, 'a> Admitted<'b, 'a> {
	pub const fn program(&self) -> &'a crate::ssa::VerifiedRoutineProgram {
		self.bindings.program
	}
	pub const fn steps(&self) -> usize {
		self.bindings.steps
	}
	pub const fn into_replay(self) -> (Broadcast, Replay<'b, 'a>) {
		(self.broadcast, Replay(self.bindings))
	}
}

// Errors on this side denote an inconsistent walker, never another
// program failure. Replay cannot supply other captures or arguments.
pub struct Replay<'b, 'a>(&'b mut Bindings<'a>);
type Result<T> = std::result::Result<T, &'static str>;
impl<'a> Replay<'_, 'a> {
	pub fn wire_slots(&self) -> Result<(&'a [usize], &'a [usize])> {
		let frame = self.0.stack.last().ok_or("no active binding")?;
		let width = frame.body.linear_arguments.len().saturating_sub(1);
		self.0
			.program
			.coherent_slots(frame.id)
			.and_then(|slots| slots.split_at_checked(width))
			.ok_or("missing formal qubits")
	}
	pub fn body(&self) -> Result<&'a CoherentBody> {
		self.0
			.stack
			.last()
			.map(|frame| frame.body)
			.ok_or("no active binding")
	}
	// Check before looping over any fixed repetition. An empty child
	// still participates in admission, even if its parent repeats it.
	pub fn has_work(&self, position: usize) -> Result<bool> {
		let item = self
			.body()?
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
	pub fn child_has_work(&self, position: usize, ordinal: usize) -> Result<bool> {
		let item = self
			.body()?
			.instructions
			.get(position)
			.ok_or("instruction index")?;
		let child = item
			.operation
			.bindings()
			.nth(ordinal)
			.ok_or("missing child")?;
		Ok(item.modifiers.repeat.get() != 0
			&& *self
				.0
				.nonempty
				.get(child.routine.index())
				.ok_or("missing child")?)
	}
	pub fn enter(&mut self, position: usize, child: usize) -> Result<()> {
		let binding = self
			.body()?
			.instructions
			.get(position)
			.and_then(|item| item.operation.bindings().nth(child))
			.ok_or("missing child")?;
		self.0
			.bind_child::<Infallible>(binding, Evaluation::Replay)
			.map_err(|_| "admitted child arguments changed")?;
		let frame = Frame::new::<Infallible>(self.0.program.program(), binding.routine, 1, false)
			.map_err(|_| "missing admitted child")?;
		for item in frame.instructions {
			self.0
				.scalars
				.evaluate::<Infallible>(item)
				.map_err(|_| "admitted scalar inputs changed")?;
		}
		self.0.stack.push(frame);
		Ok(())
	}
	pub fn leave(&mut self) -> Result<()> {
		if self.0.stack.len() <= 1 {
			return Err("cannot leave the admitted root");
		}
		self.0.stack.pop();
		Ok(())
	}
	pub fn matrix(&self, capture: usize) -> Result<&'a crate::NumericalOperator> {
		let Some(crate::QuantumPayload::Matrix { matrix, .. }) =
			self.0.program.captures().quantum.get(&capture)
		else {
			return Err("missing admitted matrix");
		};
		Ok(matrix)
	}

	pub fn phase(&self, position: usize) -> Result<f64> {
		let term = self.body()?.phase.get(position).ok_or("phase index")?;
		self.0
			.scalars
			.angle::<Infallible>(&term.angle, Evaluation::Replay)
			.map_err(|_| "admitted phase changed")
	}
	pub fn gate_argument(&self, position: usize, index: usize) -> Result<f64> {
		let item = self
			.body()?
			.instructions
			.get(position)
			.ok_or("instruction index")?;
		let Op::Gate { angles, .. } = &item.operation else {
			return Err("expected gate");
		};
		let angle = angles.get(index).ok_or("gate argument index")?;
		self.0
			.scalars
			.angle::<Infallible>(angle, Evaluation::Replay)
			.map_err(|_| "admitted angle changed")
	}
}
