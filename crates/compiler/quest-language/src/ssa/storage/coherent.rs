//! Coherent definitions retain one binding per child, independent of repetitions.
use super::{Error, Reader, Result, Writer, io::Output};
use crate::{
	matrix::UnitaryAdmission,
	ssa::{
		CoherentBody, CoherentInstruction, CoherentOperation as Op, PhaseTerm, RoutineAngle,
		RoutineBinding, RoutineProgram,
	},
};

impl<'p, W: Output> Writer<'p, W> {
	fn angle(&mut self, p: &RoutineProgram, angle: &'p RoutineAngle) -> Result<()> {
		match angle {
			RoutineAngle::Expression(angle) => {
				self.tag(0)?;
				self.expression(angle, p)
			}
			RoutineAngle::Value(id) => {
				self.tag(1)?;
				self.index(id.index())
			}
			RoutineAngle::Bound { radians, target } => {
				self.tag(2)?;
				self.bound(*radians, target.as_ref())
			}
		}
	}
	fn binding(&mut self, p: &RoutineProgram, b: &'p RoutineBinding) -> Result<()> {
		self.index(b.routine.index())?;
		self.indices(&b.wires)?;
		self.list(&b.angles, |w, a| w.angle(p, a))
	}
	fn operation(&mut self, p: &RoutineProgram, op: &'p Op) -> Result<()> {
		match op {
			Op::Gate { gate, angles } => {
				self.tag(0)?;
				self.gate(*gate)?;
				self.list(angles, |w, a| w.angle(p, a))
			}
			Op::Matrix { capture, admission } => {
				self.tag(1)?;
				self.index(*capture)?;
				self.word(admission.tolerance.to_bits())?;
				self.word(admission.residual.to_bits())
			}
			Op::Fence => self.tag(2),
			Op::Call(b) => {
				self.tag(3)?;
				self.binding(p, b)
			}
			Op::Conjugation { outside, middle } => {
				self.tag(4)?;
				self.binding(p, outside)?;
				self.binding(p, middle)
			}
			Op::Select {
				selector,
				zero,
				one,
			} => {
				self.tag(5)?;
				self.index(*selector)?;
				self.binding(p, zero)?;
				self.binding(p, one)
			}
		}
	}
	pub(super) fn coherent(&mut self, p: &RoutineProgram, body: &'p CoherentBody) -> Result<()> {
		self.optional(body.bindings, |w, id| w.index(id.index()))?;
		self.list(&body.phase, |w, term| {
			w.index(term.before_instruction)?;
			w.angle(p, &term.angle)?;
			w.flag(term.adjoint)?;
			w.index(term.repeat.get())?;
			w.span(term.span)
		})?;
		self.linear(&body.linear_arguments)?;
		self.list(&body.instructions, |w, item| {
			w.operation(p, &item.operation)?;
			w.fixed(&item.modifiers)?;
			w.linear_ids(&item.linear_operands)?;
			w.linear(&item.linear_results)?;
			w.span(item.span)
		})?;
		self.linear_ids(&body.linear_outputs)
	}
}
impl Reader<'_> {
	fn angle(&mut self, p: &RoutineProgram) -> Result<RoutineAngle> {
		match self.tag()? {
			0 => self.expression(p).map(RoutineAngle::Expression),
			1 => self.id(p).map(RoutineAngle::Value),
			2 => {
				let (radians, target) = self.bound()?;
				Ok(RoutineAngle::Bound { radians, target })
			}
			_ => Err(Error::invalid("unknown routine angle")),
		}
	}
	fn binding(&mut self, p: &RoutineProgram) -> Result<RoutineBinding> {
		Ok(RoutineBinding {
			routine: p.routine_id(self.index()?),
			wires: self.indices()?,
			angles: self.list(9, |r| r.angle(p))?,
		})
	}
	fn operation(&mut self, p: &RoutineProgram) -> Result<Op> {
		Ok(match self.tag()? {
			0 => Op::Gate {
				gate: self.gate()?,
				angles: self.list(9, |r| r.angle(p))?,
			},
			1 => Op::Matrix {
				capture: self.index()?,
				admission: UnitaryAdmission {
					tolerance: f64::from_bits(self.word()?),
					residual: f64::from_bits(self.word()?),
				},
			},
			2 => Op::Fence,
			3 => Op::Call(self.binding(p)?),
			4 => Op::Conjugation {
				outside: self.binding(p)?,
				middle: self.binding(p)?,
			},
			5 => Op::Select {
				selector: self.index()?,
				zero: self.binding(p)?,
				one: self.binding(p)?,
			},
			_ => return Err(Error::invalid("unknown coherent operation")),
		})
	}
	pub(super) fn coherent(
		&mut self,
		p: &RoutineProgram,
		captures: &crate::ssa::Captures,
	) -> Result<CoherentBody> {
		Ok(CoherentBody {
			bindings: self.optional(|r| Ok(p.block_id(r.index()?)))?,
			phase: self.list(27, |r| {
				Ok(PhaseTerm {
					before_instruction: r.index()?,
					angle: r.angle(p)?,
					adjoint: r.flag()?,
					repeat: r.repeat()?,
					span: r.span()?,
				})
			})?,
			linear_arguments: self.linear(p)?,
			instructions: self.list(35, |r| {
				let operation = r.operation(p)?;
				if let Op::Matrix { capture, .. } = operation {
					let Some(crate::QuantumPayload::Matrix { matrix, .. }) =
						captures.quantum.get(&capture)
					else {
						return Err(Error::invalid("expected stored matrix capture"));
					};
					r.payloads.coherent_product(matrix)?;
				}
				Ok(CoherentInstruction {
					operation,
					modifiers: r.fixed()?,
					linear_operands: r.linear_ids(p)?,
					linear_results: r.linear(p)?,
					span: r.span()?,
				})
			})?,
			linear_outputs: self.linear_ids(p)?,
		})
	}
}
