//! PROTOTYPE, throwaway. The linear form.
//!
//! A register is one linear value whose type records which elements are out.
//! Classical instructions are today's SSA instructions, unchanged.
use crate::ssa::{
	BlockId, CallArgument, GateModifier, Instruction, RegionId, SlotId, ValueId,
};
use crate::{GateKind, SourceSpan};
use std::collections::BTreeSet;

pub type Lv = usize;
/// One operand: a single qubit, one whole register, or a register given as its elements.
pub type Bundle = Vec<Lv>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LTy {
	Qubit,
	/// A register of `width` qubits with the listed elements taken out.
	Reg { width: usize, out: BTreeSet<usize> },
	/// What is left of a register after a checked take. Only its own put accepts it.
	Held { width: usize, count: usize },
	Order,
}
impl LTy {
	pub fn whole(width: usize) -> Self {
		Self::Reg { width, out: BTreeSet::new() }
	}
	/// Only these may cross a block edge, call or return.
	pub fn crosses(&self) -> bool {
		match self {
			Self::Qubit | Self::Order => true,
			Self::Reg { out, .. } => out.is_empty(),
			Self::Held { .. } => false,
		}
	}
}

/// Where a value's qubits live. Promotion may not permute them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Home {
	Whole(SlotId),
	Element(SlotId, usize),
	/// Element `position` of the checked take that made value `held`.
	Taken { held: Lv, position: usize },
	Order,
}

#[derive(Debug, Clone)]
pub struct LArg {
	pub value: Lv,
	pub ty: LTy,
	pub home: Home,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Index {
	Static(usize),
	Dynamic(ValueId),
}

#[derive(Debug, Clone)]
pub enum LCallArg {
	Classical(CallArgument),
	Quantum(Bundle),
}

#[derive(Debug, Clone)]
pub enum LOp {
	Classical(Instruction),
	/// Results: one register, or one qubit per element.
	Alloc { slot: SlotId, width: usize },
	/// Take elements at known positions. Cannot fail.
	TakeStatic { reg: Lv, indices: Vec<usize> },
	/// Put them back. Cannot fail.
	PutStatic { reg: Lv, elements: Vec<(usize, Lv)> },
	/// Take every run-time operand of one operation. Tests all bounds, then distinctness.
	/// Results: one qubit per operand in order, then one `Held` per register.
	Take { regs: Vec<Lv>, operands: Vec<(usize, Index)>, proven: bool },
	/// Put a whole checked take back. No index operand, cannot fail.
	Put { held: Lv, qubits: Vec<Lv> },
	Gate {
		gate: GateKind,
		arguments: Vec<ValueId>,
		modifiers: Vec<GateModifier>,
		operands: Vec<Bundle>,
	},
	Call {
		region: RegionId,
		arguments: Vec<LCallArg>,
		controls: Vec<Bundle>,
		modifiers: Vec<GateModifier>,
		result: Option<ValueId>,
	},
	Measure { operand: Bundle, result: ValueId },
	Reset { operand: Bundle },
	Barrier { operands: Vec<Lv> },
	Payload { capture: usize, operands: Vec<Lv> },
}

#[derive(Debug, Clone)]
pub struct LInst {
	pub op: LOp,
	pub results: Vec<LArg>,
	/// The order token this instruction consumes and returns.
	pub order: Option<(Lv, Lv)>,
	/// Today's memory result, kept so classical storage ops still find it.
	pub memory: Option<ValueId>,
	pub span: Option<SourceSpan>,
	/// Position in the source block, for comparing with today's analyses.
	pub origin: usize,
}

#[derive(Debug, Clone)]
pub struct LEdge {
	pub target: BlockId,
	pub classical: Vec<ValueId>,
	pub linear: Vec<Lv>,
}

#[derive(Debug, Clone)]
pub enum LTerm {
	Jump(LEdge),
	Branch { condition: ValueId, then_edge: LEdge, else_edge: LEdge },
	/// `Return` and `End`: every qubit the region holds goes back, in place.
	Exit { value: Option<ValueId>, linear: Vec<Lv> },
}

#[derive(Debug, Clone)]
pub struct LBlock {
	pub id: BlockId,
	pub region: RegionId,
	pub classical: Vec<ValueId>,
	pub linear: Vec<LArg>,
	pub instructions: Vec<LInst>,
	pub term: LTerm,
}

#[derive(Debug, Clone)]
pub struct LRegion {
	pub id: RegionId,
	pub entry: BlockId,
	pub gate: bool,
	/// Quantum parameter slots and widths, in signature order.
	pub quantum: Vec<(SlotId, usize)>,
	/// True if a call must be ordered: it can fail, measure or reset.
	pub ordered: bool,
}

#[derive(Debug, Clone)]
pub struct LProgram {
	pub regions: Vec<LRegion>,
	/// Indexed by block id; unreachable blocks are dropped.
	pub blocks: Vec<Option<LBlock>>,
	pub entry: RegionId,
	pub next: Lv,
}
impl LInst {
	/// Linear values consumed, including the order token.
	pub fn uses(&self) -> Vec<Lv> {
		let mut uses = match &self.op {
			LOp::Classical(_) | LOp::Alloc { .. } => vec![],
			LOp::TakeStatic { reg, .. } => vec![*reg],
			LOp::PutStatic { reg, elements } => {
				std::iter::once(*reg).chain(elements.iter().map(|e| e.1)).collect()
			}
			LOp::Take { regs, .. } => regs.clone(),
			LOp::Put { held, qubits } => {
				std::iter::once(*held).chain(qubits.iter().copied()).collect()
			}
			LOp::Gate { operands, .. } => operands.concat(),
			LOp::Barrier { operands } | LOp::Payload { operands, .. } => operands.clone(),
			LOp::Call { arguments, controls, .. } => arguments
				.iter()
				.flat_map(|a| match a {
					LCallArg::Quantum(v) => v.clone(),
					LCallArg::Classical(_) => vec![],
				})
				.chain(controls.concat())
				.collect(),
			LOp::Measure { operand, .. } | LOp::Reset { operand } => operand.clone(),
		};
		uses.extend(self.order.map(|o| o.0));
		uses
	}
	/// Classical SSA values read, without the memory token.
	pub fn classical_uses(&self) -> Vec<ValueId> {
		let powers = |m: &[GateModifier]| {
			m.iter()
				.filter_map(|m| if let GateModifier::Power(v) = m { Some(*v) } else { None })
				.collect::<Vec<_>>()
		};
		match &self.op {
			LOp::Classical(i) => {
				let memory = i.kind.memory();
				i.kind.operands().into_iter().filter(|v| Some(*v) != memory).collect()
			}
			LOp::Take { operands, .. } => operands
				.iter()
				.filter_map(|(_, i)| if let Index::Dynamic(v) = i { Some(*v) } else { None })
				.collect(),
			LOp::Gate { arguments, modifiers, .. } => {
				arguments.iter().copied().chain(powers(modifiers)).collect()
			}
			LOp::Call { arguments, modifiers, .. } => arguments
				.iter()
				.flat_map(|a| match a {
					LCallArg::Classical(CallArgument::Value(v)) => vec![*v],
					LCallArg::Classical(CallArgument::Reference { place, .. }) => {
						place.indices.clone()
					}
					LCallArg::Quantum(_) => vec![],
				})
				.chain(powers(modifiers))
				.collect(),
			_ => vec![],
		}
	}
	pub fn classical_defs(&self) -> Vec<ValueId> {
		match &self.op {
			LOp::Classical(i) => i.results.iter().map(|r| r.id).collect(),
			LOp::Measure { result, .. } => vec![*result],
			LOp::Call { result, .. } => result.iter().copied().collect(),
			_ => vec![],
		}
	}
	/// Reads or writes classical storage, whose order today's memory token keeps.
	pub fn touches_storage(&self) -> bool {
		match &self.op {
			LOp::Classical(i) => i.kind.memory().is_some(),
			LOp::Call { arguments, .. } => arguments.iter().any(|a| {
				matches!(a, LCallArg::Classical(CallArgument::Reference { .. }))
			}),
			_ => false,
		}
	}
	/// Take and put move no amplitudes.
	pub fn is_quantum_work(&self) -> bool {
		matches!(
			self.op,
			LOp::Gate { .. }
				| LOp::Call { .. } | LOp::Measure { .. }
				| LOp::Reset { .. } | LOp::Payload { .. }
		)
	}
}
impl LTerm {
	pub fn edges(&self) -> Vec<&LEdge> {
		match self {
			Self::Jump(e) => vec![e],
			Self::Branch { then_edge, else_edge, .. } => vec![then_edge, else_edge],
			Self::Exit { .. } => vec![],
		}
	}
}
