//! Straight-line instructions on the positions of a coherent signature.
//! Each occurrence both consumes and returns the same wire positions.
//! An adjoint changes traversal, never the definition or any child entry.

use super::{RoutineId, SemanticError};
use crate::ssa::{BlockId, LinearId, LinearValue, ValueId};
use crate::{
	Angle, BoundAngleTarget, GateKind, SourceSpan, matrix::UnitaryAdmission, quantum::ControlState,
};

/// A fixed nonnegative count. Zero retains every binding and caller check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RepeatCount(usize);

impl RepeatCount {
	pub const ONE: Self = Self(1);

	#[must_use]
	pub const fn get(self) -> usize {
		self.0
	}

	/// Compose a further fixed repetition without expanding any operation.
	/// # Errors
	/// Rejects a count outside the program's addressable range.
	pub fn checked_mul(self, factor: usize) -> Result<Self, SemanticError> {
		self.0
			.checked_mul(factor)
			.map(Self)
			.ok_or_else(|| SemanticError::budget("routine repeat count overflow"))
	}
}

impl Default for RepeatCount {
	fn default() -> Self {
		Self::ONE
	}
}

/// A factor of a runtime power. Keeping constant factors in source order
/// preserves overflow before a later zero, even between runtime inputs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PowerFactor {
	Known(i128),
	Value(ValueId),
}

/// Repetition in an effectful block. The loop encloses the complete
/// broadcast. It has no CFG edge and adds no source steps.
///
/// Resolve the signed product once, before checking distinctness.
/// A negative product toggles the adjoint, and its magnitude gives the
/// iteration count. Even at zero, check all operands and caller bindings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Repetition {
	Fixed(RepeatCount),
	Loop(Vec<PowerFactor>),
}

impl Default for Repetition {
	fn default() -> Self {
		Self::Fixed(RepeatCount::ONE)
	}
}

impl Repetition {
	pub(crate) fn powers(&self) -> impl Iterator<Item = ValueId> + '_ {
		let factors = match self {
			Self::Fixed(_) => &[][..],
			Self::Loop(factors) => factors.as_slice(),
		};
		factors.iter().filter_map(|factor| match factor {
			PowerFactor::Known(_) => None,
			PowerFactor::Value(id) => Some(*id),
		})
	}
}

/// One normalized set of modifiers. The signs follow the wire order of
/// the explicit controls. CFG builtins have a control prefix. User calls
/// and coherent instructions have a control suffix.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallModifiers<N = RepeatCount> {
	pub controls: Vec<ControlState>,
	pub adjoint: bool,
	pub repeat: N,
}

impl<N: Default> Default for CallModifiers<N> {
	fn default() -> Self {
		Self {
			controls: Vec::new(),
			adjoint: false,
			repeat: N::default(),
		}
	}
}

/// A retained angle source. Opaque radians remain opaque, including signed zero.
#[derive(Debug, Clone)]
pub enum RoutineAngle {
	/// Formal references use the containing program's angle owner and slot indices.
	Expression(Angle),
	/// The caller evaluated and checked this scalar before entering the body.
	Value(ValueId),
	/// Preserve both the executed bits and the independently checked target
	/// carried by a bound finite instruction, when available.
	Bound {
		radians: f64,
		target: Option<BoundAngleTarget>,
	},
}

/// An unconditional contribution to one routine's phase.
///
/// Ordered terms
/// preserve source obligations without rounding their sum or assuming
/// exact algebra for opaque bindings. A controlled phase stays a gate.
#[derive(Debug, Clone)]
pub struct PhaseTerm {
	/// Number of preceding instructions. A position equal to the body length
	/// follows its last instruction. Ties preserve source request order.
	pub before_instruction: usize,
	pub angle: RoutineAngle,
	pub adjoint: bool,
	pub repeat: RepeatCount,
	pub span: Option<SourceSpan>,
}

/// Actuals in signature order within each category.
///
/// Wires are positions
/// within the instruction's non-control operands. The same child can have
/// distinct bindings, while the enclosing instruction consumes each input once.
#[derive(Debug, Clone)]
pub struct RoutineBinding {
	pub routine: RoutineId,
	pub wires: Vec<usize>,
	pub angles: Vec<RoutineAngle>,
}

#[derive(Debug, Clone)]
pub enum CoherentOperation {
	/// Intrinsic controls precede targets. A global phase here has at least
	/// one explicit control, otherwise it belongs to the routine's phase.
	Gate {
		gate: GateKind,
		angles: Vec<RoutineAngle>,
	},
	/// Index into the same payload bank as a linear payload instruction.
	/// The verifier must check the supplied admission against this matrix.
	/// Only the operator's separate evidence can authorize a native kernel.
	Matrix {
		capture: usize,
		admission: UnitaryAdmission,
	},
	/// A finite ordering fence. A source gate barrier fails in the caller.
	Fence,
	Call(RoutineBinding),
	/// Apply the unitary outside, the middle, then the adjoint of the outside.
	/// Inherited controls and direction apply only to the middle.
	Conjugation {
		outside: RoutineBinding,
		middle: RoutineBinding,
	},
	/// The selector names a distinct position in the non-control prefix.
	Select {
		selector: usize,
		zero: RoutineBinding,
		one: RoutineBinding,
	},
}

impl CoherentOperation {
	/// Direct references in definition order. Include both arms of a select
	/// and the outside of a conjugation once, regardless of execution count.
	pub fn bindings(&self) -> impl Iterator<Item = &RoutineBinding> {
		let refs = match self {
			Self::Gate { .. } | Self::Matrix { .. } | Self::Fence => [None, None],
			Self::Call(binding) => [Some(binding), None],
			Self::Conjugation { outside, middle } => [Some(outside), Some(middle)],
			Self::Select { zero, one, .. } => [Some(zero), Some(one)],
		};
		refs.into_iter().flatten()
	}
}

#[derive(Debug, Clone)]
pub struct CoherentInstruction {
	pub operation: CoherentOperation,
	pub modifiers: CallModifiers,
	pub linear_operands: Vec<LinearId>,
	/// Each operation preserves its operand positions, controls included.
	pub linear_results: Vec<LinearValue>,
	pub span: Option<SourceSpan>,
}

#[derive(Debug, Clone, Default)]
pub struct CoherentBody {
	/// Optional scalar SSA block, owned by the routine but run by the caller
	/// before the first quantum action. Value bindings refer to definitions
	/// here. No branch or fallible work is part of the coherent walk.
	pub bindings: Option<BlockId>,
	/// A single sum in nondecreasing source position order. The empty sum
	/// denotes zero.
	pub phase: Vec<PhaseTerm>,
	/// Whole quantum parameters in signature order and the order token last.
	pub linear_arguments: Vec<LinearValue>,
	pub instructions: Vec<CoherentInstruction>,
	/// Each position returns to its original slot. Coherent execution
	/// cannot fail classically and passes the same order token through.
	pub linear_outputs: Vec<LinearId>,
}

impl CoherentBody {
	/// Borrow the phase contributions at one instruction boundary. This
	/// assumes source-ordered terms and grants no proof of that ordering.
	#[must_use]
	pub fn phase_before(&self, position: usize) -> &[PhaseTerm] {
		let start = self
			.phase
			.partition_point(|term| term.before_instruction < position);
		let end = self
			.phase
			.partition_point(|term| term.before_instruction <= position);
		self.phase.get(start..end).unwrap_or_default()
	}
}
