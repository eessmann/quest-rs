//! Control-flow bodies. Both the quantum tuple and the order token are
//! supplied to the verifier, including their definitions and outgoing IDs.
use super::{Error, Reader, Result, Writer, io::Output, program::ControlBlock};
use crate::ssa::{
	Block, CallArgument, CallModifiers, Check, Edge, Instruction, InstructionKind as K, Order,
	PowerFactor, Repetition, RoutineId, RoutineProgram, Terminator,
};

type Modifiers = CallModifiers<Repetition>;
type Operation = K<RoutineId, Modifiers>;

impl<W: Output> Writer<'_, W> {
	fn dynamic(&mut self, m: &Modifiers) -> Result<()> {
		self.modifiers(m, |w, n| match n {
			Repetition::Fixed(count) => {
				w.tag(0)?;
				w.index(count.get())
			}
			Repetition::Loop(factors) => {
				w.tag(1)?;
				w.list(factors, |w, f| match f {
					PowerFactor::Known(n) => {
						w.tag(0)?;
						w.bytes(&n.to_le_bytes())
					}
					PowerFactor::Value(v) => {
						w.tag(1)?;
						w.index(v.index())
					}
				})
			}
		})
	}
	fn argument(&mut self, arg: &CallArgument) -> Result<()> {
		match arg {
			CallArgument::Value(v) => {
				self.tag(0)?;
				self.index(v.index())
			}
			CallArgument::Reference { place, mutable } => {
				self.tag(1)?;
				self.place(place)?;
				self.flag(*mutable)
			}
			CallArgument::Quantum => self.tag(2),
		}
	}
	fn check(&mut self, check: &Check) -> Result<()> {
		match check {
			Check::Selection { register, indices } => {
				self.tag(0)?;
				self.index(*register)?;
				self.ids(indices)
			}
			Check::Power(v) => {
				self.tag(1)?;
				self.index(v.index())
			}
			Check::Reference(place) => {
				self.tag(2)?;
				self.place(place)
			}
		}
	}
	#[expect(
		clippy::too_many_lines,
		reason = "Keep all 26 instruction tags exhaustive and in the same order as their decoder"
	)]
	fn instruction(&mut self, op: &Operation) -> Result<()> {
		match op {
			K::Constant(v) => {
				self.tag(0)?;
				self.scalar(*v)
			}
			K::Unary { operator, value } => {
				self.tag(1)?;
				self.unary(*operator)?;
				self.index(value.index())
			}
			K::Binary {
				operator,
				left,
				right,
			} => {
				self.tag(2)?;
				self.binary(*operator)?;
				self.index(left.index())?;
				self.index(right.index())
			}
			K::Cast { value, ty } => {
				self.tag(3)?;
				self.index(value.index())?;
				self.scalar_type(*ty)
			}
			K::GateParameter { value } => {
				self.tag(4)?;
				self.index(value.index())
			}
			K::Array { values } => {
				self.tag(5)?;
				self.ids(values)
			}
			K::Builtin { name, arguments } => {
				self.tag(6)?;
				self.string(name)?;
				self.ids(arguments)
			}
			K::Index { value, index } => {
				self.tag(7)?;
				self.index(value.index())?;
				self.index(index.index())
			}
			K::Capture { index, ty } => {
				self.tag(8)?;
				self.index(*index)?;
				self.ty(ty)
			}
			K::RangeAdvance { current, step, end } => {
				self.tag(9)?;
				self.index(current.index())?;
				self.index(step.index())?;
				self.index(end.index())
			}
			K::Assert {
				condition,
				message,
				memory,
			} => {
				self.tag(10)?;
				self.index(condition.index())?;
				self.string(message)?;
				self.index(memory.index())
			}
			K::Input { slot, memory } => {
				self.tag(11)?;
				self.index(slot.index())?;
				self.index(memory.index())
			}
			K::AllocateArray { slot, memory } => {
				self.tag(12)?;
				self.index(slot.index())?;
				self.index(memory.index())
			}
			K::Load { place, memory } => {
				self.tag(13)?;
				self.place(place)?;
				self.index(memory.index())
			}
			K::Store {
				place,
				value,
				memory,
				initializing,
			} => {
				self.tag(14)?;
				self.place(place)?;
				self.index(value.index())?;
				self.index(memory.index())?;
				self.flag(*initializing)
			}
			K::Allocate { slot } => {
				self.tag(15)?;
				self.index(slot.index())
			}
			K::Take { indices } => {
				self.tag(16)?;
				self.indices(indices)
			}
			K::Put => self.tag(17),
			K::CheckedTake { checks } => {
				self.tag(18)?;
				self.list(checks, Self::check)
			}
			K::PutHeld => self.tag(19),
			K::Call {
				region,
				arguments,
				modifiers,
				memory,
			} => {
				self.tag(20)?;
				self.index(region.index())?;
				self.list(arguments, Self::argument)?;
				self.dynamic(modifiers)?;
				self.optional(*memory, |w, id| w.index(id.index()))
			}
			K::Measure => self.tag(21),
			K::Reset => self.tag(22),
			K::Payload { capture } => {
				self.tag(23)?;
				self.index(*capture)
			}
			K::Barrier { all } => {
				self.tag(24)?;
				self.flag(*all)
			}
			K::Gate {
				gate,
				arguments,
				modifiers,
			} => {
				self.tag(25)?;
				self.gate(*gate)?;
				self.ids(arguments)?;
				self.dynamic(modifiers)
			}
		}
	}
	fn edge(&mut self, e: &Edge) -> Result<()> {
		self.index(e.target.index())?;
		self.ids(&e.arguments)
	}
	fn terminator(&mut self, t: &Terminator) -> Result<()> {
		match t {
			Terminator::Jump(edge) => {
				self.tag(0)?;
				self.edge(edge)
			}
			Terminator::Branch {
				condition,
				then_edge,
				else_edge,
			} => {
				self.tag(1)?;
				self.index(condition.index())?;
				self.edge(then_edge)?;
				self.edge(else_edge)
			}
			Terminator::Return { value, memory } => {
				self.tag(2)?;
				self.optional(*value, |w, id| w.index(id.index()))?;
				self.index(memory.index())
			}
			Terminator::End { memory } => {
				self.tag(3)?;
				self.index(memory.index())
			}
		}
	}
	pub(super) fn block(&mut self, b: &ControlBlock) -> Result<()> {
		self.index(b.region.index())?;
		self.list(&b.arguments, Self::value)?;
		self.linear(&b.linear_arguments)?;
		self.list(&b.instructions, |w, item| {
			w.instruction(&item.kind)?;
			w.list(&item.results, Self::value)?;
			w.linear_ids(&item.linear_operands)?;
			w.linear(&item.linear_results)?;
			w.optional(item.order, |w, o| {
				w.index(o.input.index())?;
				w.index(o.output.index())
			})?;
			w.span(item.span)
		})?;
		self.optional(b.terminator.as_ref(), Self::terminator)?;
		self.linear_ids(&b.linear_outputs)?;
		self.list(&b.predecessors, |w, b| w.index(b.index()))?;
		self.flag(b.sealed)
	}
}
impl Reader<'_> {
	fn dynamic(&mut self, p: &RoutineProgram) -> Result<Modifiers> {
		self.modifiers(|r| match r.tag()? {
			0 => r.repeat().map(Repetition::Fixed),
			1 => r
				.list(9, |r| match r.tag()? {
					0 => Ok(PowerFactor::Known(i128::from_le_bytes(
						r.bytes(16)?
							.try_into()
							.map_err(|_| Error::invalid("truncated power"))?,
					))),
					1 => r.id(p).map(PowerFactor::Value),
					_ => Err(Error::invalid("unknown power factor")),
				})
				.map(Repetition::Loop),
			_ => Err(Error::invalid("unknown repetition")),
		})
	}
	fn argument(&mut self, p: &RoutineProgram) -> Result<CallArgument> {
		Ok(match self.tag()? {
			0 => CallArgument::Value(self.id(p)?),
			1 => CallArgument::Reference {
				place: self.place(p)?,
				mutable: self.flag()?,
			},
			2 => CallArgument::Quantum,
			_ => return Err(Error::invalid("unknown argument")),
		})
	}
	fn check(&mut self, p: &RoutineProgram) -> Result<Check> {
		Ok(match self.tag()? {
			0 => Check::Selection {
				register: self.index()?,
				indices: self.ids(p)?,
			},
			1 => Check::Power(self.id(p)?),
			2 => Check::Reference(self.place(p)?),
			_ => return Err(Error::invalid("unknown take check")),
		})
	}
	fn instruction(&mut self, p: &RoutineProgram) -> Result<Operation> {
		Ok(match self.tag()? {
			0 => K::Constant(self.scalar()?),
			1 => K::Unary {
				operator: self.unary()?,
				value: self.id(p)?,
			},
			2 => K::Binary {
				operator: self.binary()?,
				left: self.id(p)?,
				right: self.id(p)?,
			},
			3 => K::Cast {
				value: self.id(p)?,
				ty: self.scalar_type()?,
			},
			4 => K::GateParameter { value: self.id(p)? },
			5 => K::Array {
				values: self.ids(p)?,
			},
			6 => K::Builtin {
				name: self.string()?,
				arguments: self.ids(p)?,
			},
			7 => K::Index {
				value: self.id(p)?,
				index: self.id(p)?,
			},
			8 => K::Capture {
				index: self.index()?,
				ty: self.ty()?,
			},
			9 => K::RangeAdvance {
				current: self.id(p)?,
				step: self.id(p)?,
				end: self.id(p)?,
			},
			10 => K::Assert {
				condition: self.id(p)?,
				message: self.string()?,
				memory: self.id(p)?,
			},
			11 => K::Input {
				slot: p.slot_id(self.index()?),
				memory: self.id(p)?,
			},
			12 => K::AllocateArray {
				slot: p.slot_id(self.index()?),
				memory: self.id(p)?,
			},
			13 => K::Load {
				place: self.place(p)?,
				memory: self.id(p)?,
			},
			14 => K::Store {
				place: self.place(p)?,
				value: self.id(p)?,
				memory: self.id(p)?,
				initializing: self.flag()?,
			},
			15 => K::Allocate {
				slot: p.slot_id(self.index()?),
			},
			16 => K::Take {
				indices: self.indices()?,
			},
			17 => K::Put,
			18 => K::CheckedTake {
				checks: self.list(9, |r| r.check(p))?,
			},
			19 => K::PutHeld,
			20 => K::Call {
				region: p.routine_id(self.index()?),
				arguments: self.list(1, |r| r.argument(p))?,
				modifiers: self.dynamic(p)?,
				memory: self.optional(|r| r.id(p))?,
			},
			21 => K::Measure,
			22 => K::Reset,
			23 => K::Payload {
				capture: self.index()?,
			},
			24 => K::Barrier { all: self.flag()? },
			25 => K::Gate {
				gate: self.gate()?,
				arguments: self.ids(p)?,
				modifiers: self.dynamic(p)?,
			},
			_ => return Err(Error::invalid("unknown stored instruction")),
		})
	}
	fn edge(&mut self, p: &RoutineProgram) -> Result<Edge> {
		Ok(Edge {
			target: p.block_id(self.index()?),
			arguments: self.ids(p)?,
		})
	}
	fn terminator(&mut self, p: &RoutineProgram) -> Result<Terminator> {
		Ok(match self.tag()? {
			0 => Terminator::Jump(self.edge(p)?),
			1 => Terminator::Branch {
				condition: self.id(p)?,
				then_edge: self.edge(p)?,
				else_edge: self.edge(p)?,
			},
			2 => Terminator::Return {
				value: self.optional(|r| r.id(p))?,
				memory: self.id(p)?,
			},
			3 => Terminator::End {
				memory: self.id(p)?,
			},
			_ => return Err(Error::invalid("unknown stored terminator")),
		})
	}
	pub(super) fn block(&mut self, p: &RoutineProgram, i: usize) -> Result<ControlBlock> {
		Ok(Block {
			id: p.block_id(i),
			region: p.routine_id(self.index()?),
			arguments: self.list(9, |r| r.value(p))?,
			linear_arguments: self.linear(p)?,
			instructions: self.list(27, |r| {
				Ok(Instruction {
					kind: r.instruction(p)?,
					results: r.list(9, |r| r.value(p))?,
					linear_operands: r.linear_ids(p)?,
					linear_results: r.linear(p)?,
					order: r.optional(|r| {
						Ok(Order {
							input: r.linear_id(p)?,
							output: r.linear_id(p)?,
						})
					})?,
					span: r.span()?,
				})
			})?,
			terminator: self.optional(|r| r.terminator(p))?,
			linear_outputs: self.linear_ids(p)?,
			predecessors: self.list(8, |r| Ok(p.block_id(r.index()?)))?,
			sealed: self.flag()?,
		})
	}
}
