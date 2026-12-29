//! Count the supplied storage once per definition. Never follow call edges.

use super::{
	CoherentBody, CoherentInstruction, CoherentOperation, PhaseTerm, Routine, RoutineAngle,
	RoutineBinding, RoutineBody, RoutineProgram, SemanticError,
};
use crate::semantic::retained::{Heap, sum};

impl RoutineProgram {
	/// Owned candidate storage, including unused vector capacity and nested
	/// angle sources. Shared angle allocations are charged conservatively per use.
	/// The separate capture bank owns and accounts for matrix storage.
	/// # Errors
	/// Rejects byte arithmetic overflow.
	pub fn retained_bytes(&self) -> Result<usize, SemanticError> {
		sum([
			size_of::<Self>(),
			self.source.heap()?,
			self.routines.heap()?,
			self.blocks.heap()?,
			self.slots.heap()?,
		])
	}
}

impl Heap for Routine {
	fn heap(&self) -> Result<usize, SemanticError> {
		let body = match &self.body {
			RoutineBody::ControlFlow { .. } => 0,
			RoutineBody::Coherent(CoherentBody {
				phase,
				instructions,
				linear_arguments,
				linear_outputs,
				..
			}) => sum([
				phase.heap()?,
				instructions.heap()?,
				linear_arguments.heap()?,
				linear_outputs.heap()?,
			])?,
		};
		sum([
			self.name.heap()?,
			self.parameters.heap()?,
			self.result.heap()?,
			body,
		])
	}
}

impl Heap for PhaseTerm {
	fn heap(&self) -> Result<usize, SemanticError> {
		self.angle.heap()
	}
}

impl Heap for RoutineAngle {
	fn heap(&self) -> Result<usize, SemanticError> {
		match self {
			Self::Value(_) | Self::Bound { target: None, .. } => Ok(0),
			Self::Bound {
				target: Some(target),
				..
			} => target
				.coefficient_bytes()
				.map_err(|_| SemanticError::budget("bound routine angle storage overflow")),
			Self::Expression(angle) => angle
				.retained_bytes()
				.map_err(|_| SemanticError::budget("routine angle storage overflow")),
		}
	}
}

impl Heap for RoutineBinding {
	fn heap(&self) -> Result<usize, SemanticError> {
		sum([self.wires.heap()?, self.angles.heap()?])
	}
}

impl Heap for CoherentInstruction {
	fn heap(&self) -> Result<usize, SemanticError> {
		let op = match &self.operation {
			CoherentOperation::Gate { angles, .. } => angles.heap()?,
			CoherentOperation::Matrix { .. } | CoherentOperation::Fence => 0,
			CoherentOperation::Call(binding) => binding.heap()?,
			CoherentOperation::Conjugation { outside, middle } => {
				sum([outside.heap()?, middle.heap()?])?
			}
			CoherentOperation::Select { zero, one, .. } => sum([zero.heap()?, one.heap()?])?,
		};
		sum([
			self.modifiers.heap()?,
			op,
			self.linear_operands.heap()?,
			self.linear_results.heap()?,
		])
	}
}

impl Heap for super::CallModifiers {
	fn heap(&self) -> Result<usize, SemanticError> {
		super::bytes::<crate::quantum::ControlState>(self.controls.capacity())
	}
}

impl Heap for super::CallModifiers<super::Repetition> {
	fn heap(&self) -> Result<usize, SemanticError> {
		let factors = match &self.repeat {
			super::Repetition::Fixed(_) => 0,
			super::Repetition::Loop(values) => {
				super::bytes::<super::PowerFactor>(values.capacity())?
			}
		};
		sum([
			super::bytes::<crate::quantum::ControlState>(self.controls.capacity())?,
			factors,
		])
	}
}
