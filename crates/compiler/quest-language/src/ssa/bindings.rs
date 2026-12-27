//! Source work retained for caller evaluation. These are untrusted until
//! the containing candidate, including all its captures, passes verification.
use super::{CallModifiers, Place, RoutineId, ValueId};
use crate::{
	GateKind, SourceSpan,
	semantic::{
		SemanticError,
		retained::{Heap, sum},
	},
};
use std::ops::Range;

/// One entry per compact block. The original indices are for diagnostics
/// only. Static selection can remove entire blocks before linear promotion.
#[derive(Debug, Clone)]
pub struct BlockSource {
	pub routine: RoutineId,
	pub index: usize,
	/// Empty for ordinary CFG blocks. Even an empty gate has a block,
	/// a frame and a terminator to charge at its invocation.
	pub path: Vec<BindingBlock>,
}

#[derive(Debug, Clone)]
pub struct BindingBlock {
	pub index: usize,
	/// The original terminator position also covers checkpoints without
	/// a scalar or linear result, including a trailing barrier.
	pub terminator: usize,
	pub steps: Vec<Step>,
	/// A single selected successor, or return. No runtime branches or
	/// references to discarded memory arguments survive selection.
	pub next: Option<usize>,
}

/// One original instruction. Conversions inserted for a builtin are part
/// of that instruction, before its operand checks, at no extra step cost.
#[derive(Debug, Clone)]
pub struct Step {
	pub instruction: usize,
	pub span: Option<SourceSpan>,
	pub scalars: Range<usize>,
	pub action: Action,
}

#[derive(Debug, Clone)]
pub enum Action {
	Scalar(ValueId),
	Quantum {
		target: Target,
		/// Builtin arguments before the implicit radians conversions.
		/// A child's arguments already have explicit scalar conversions.
		arguments: Vec<ValueId>,
		/// In source order. Builtin controls are a prefix, child controls a suffix.
		operands: Vec<Place>,
		site: Site,
	},
	/// Bounds, distinctness and a dispatch step precede the original
	/// barrier failure. A finite ordering fence is a separate operation.
	Barrier(Vec<Place>),
}

#[derive(Debug, Clone)]
pub enum Site {
	Phase(usize),
	Operation(usize),
	/// The original builtin is still checked and charged at this site.
	Edited(Box<EditedSite>),
	/// No linear tuple can encode two uses of one width-one formal.
	/// After all bounds, the builtin expansion limit precedes alias.
	Collision(CallModifiers),
}

#[derive(Debug, Clone)]
pub struct EditedSite {
	/// The position in the current body, including empty replacements.
	pub start: usize,
	pub original: CallModifiers,
	/// Results of the original source conversions, even after deletion.
	pub radians: Vec<ValueId>,
	/// One correspondence per consecutive emitted instruction.
	pub emissions: Vec<Emission>,
}

/// Projections into original static builtins of this source block.
/// The pair is (original instruction, argument or operand ordinal).
/// Neither coordinate changes when SSA IDs are rebased.
#[derive(Debug, Clone)]
pub struct Emission {
	pub origin: usize,
	pub arguments: Vec<(usize, usize)>,
	pub operands: Vec<(usize, usize)>,
	pub modifiers: CallModifiers,
}

impl Heap for Emission {
	fn heap(&self) -> Result<usize, SemanticError> {
		sum([
			self.arguments.heap()?,
			self.operands.heap()?,
			self.modifiers.heap()?,
		])
	}
}

impl Heap for EditedSite {
	fn heap(&self) -> Result<usize, SemanticError> {
		sum([
			self.original.heap()?,
			self.radians.heap()?,
			self.emissions.heap()?,
		])
	}
}

#[derive(Debug, Clone, Copy)]
pub enum Target {
	Gate(GateKind),
	Call(RoutineId),
}

impl Heap for BlockSource {
	fn heap(&self) -> Result<usize, SemanticError> {
		self.path.heap()
	}
}
impl Heap for BindingBlock {
	fn heap(&self) -> Result<usize, SemanticError> {
		self.steps.heap()
	}
}
impl Heap for Step {
	fn heap(&self) -> Result<usize, SemanticError> {
		match &self.action {
			Action::Scalar(_) => Ok(0),
			Action::Barrier(operands) => operands.heap(),
			Action::Quantum {
				arguments,
				site,
				operands,
				..
			} => sum([
				arguments.heap()?,
				operands.heap()?,
				match site {
					Site::Collision(modifiers) => modifiers.heap()?,
					Site::Edited(site) => site.heap()?,
					Site::Phase(_) | Site::Operation(_) => 0,
				},
			]),
		}
	}
}

#[cfg_attr(
	not(test),
	expect(dead_code, reason = "awaits the structured pass switch")
)]
pub mod edit;
