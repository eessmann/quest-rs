//! Compute matrices from defining actions. Each result replaces its operand
//! at the same physical position. Execution layouts and recipes play no role.
mod budget;
mod dense;
mod scalar;
#[cfg(test)]
mod tests;
use budget::Budget;

use crate::{Complex64 as C, Error, NumericalPolicy, encoding::matrix};
use dense::{Matrix, Wires, identity, power};
use quest_compile::{
	ControlState, Routine,
	language::{
		GateKind, SourceSpan,
		classical::ValueError,
		routine::{
			Coherent,
			inspect::{self, RoutineDefinition},
		},
		ssa::{CoherentInstruction, CoherentOperation as Op, LinearId},
	},
};
use std::ops::Mul;

#[derive(Debug, thiserror::Error)]
pub enum Failure {
	#[error(transparent)]
	Model(#[from] Error),
	#[error("scalar binding failed at {span:?}: {cause}")]
	Scalar {
		#[source]
		cause: ValueError,
		span: Option<SourceSpan>,
	},
}

impl From<ValueError> for Failure {
	fn from(cause: ValueError) -> Self {
		Self::Scalar { cause, span: None }
	}
}

impl Failure {
	// Prefer the original arithmetic instruction over its enclosing site.
	const fn located(mut self, location: Option<SourceSpan>) -> Self {
		if let Self::Scalar { span, .. } = &mut self
			&& span.is_none()
		{
			*span = location;
		}
		self
	}
}

pub type Result<T> = std::result::Result<T, Failure>;

pub fn materialize_oracle<K: Coherent>(
	oracle: &Routine<K>,
	policy: NumericalPolicy,
) -> Result<Matrix> {
	if oracle.num_angles() != 0 {
		return Err(Error::Encoding("unbound oracle angles").into());
	}
	let width = oracle.num_qubits();
	let dim = dense::bit(width)?;
	let local = definition(
		inspect::routine(oracle),
		std::iter::empty(),
		oracle.repetitions() != 0,
		dim,
		policy,
	)?;
	let action = power(local, oracle.is_adjoint(), oracle.repetitions(), policy)?;
	if oracle.controls().is_empty() {
		return Ok(action);
	}
	let mut result = identity(width, policy)?;
	let mut placement = Wires::of(0..width)?;
	placement.suffix(oracle.controls())?;
	placement.apply(action.as_ref(), &mut result, policy)?;
	Ok(result)
}

pub fn apply_call(
	call: &quest_compile::language::routine::BoundInvocation,
	output: &mut Matrix,
	policy: NumericalPolicy,
) -> Result<()> {
	let site = call.symbolic();
	let mut placement = Wires::of(site.targets().iter().map(|q| q.index()))?;
	for control in site.controls() {
		placement.control(control.qubit().index(), control.state())?;
	}
	let actuals = call.arguments().map(|(radians, _)| Ok(radians));
	let local = definition(
		inspect::invocation(site),
		actuals,
		site.repeat().get() != 0,
		output.nrows(),
		policy,
	)?;
	let action = power(local, site.is_adjoint(), site.repeat().get(), policy)?;
	Ok(placement.apply(action.as_ref(), output, policy)?)
}

struct Frame<'a> {
	def: RoutineDefinition<'a>,
	previous: usize,
	active: bool,
	bindings: scalar::Bindings<'a>,
	live: Vec<LinearId>,
	result: Matrix,
	index: usize,
	phase: usize,
	first: Option<Matrix>,
	second: Option<Matrix>,
}

impl<'a> Frame<'a> {
	fn new(
		def: RoutineDefinition<'a>,
		args: impl ExactSizeIterator<Item = Result<f64>>,
		active: bool,
		budget: &mut Budget,
		policy: NumericalPolicy,
	) -> Result<Self> {
		let (_, qubits) = def
			.body()
			.linear_arguments
			.split_last()
			.ok_or(Error::Encoding("routine interface"))?;
		Ok(Self {
			active,
			previous: budget.enter(def, args.len())?,
			def,
			bindings: scalar::Bindings::new(def, args)?,
			result: identity(qubits.len(), policy)?,
			live: qubits.iter().map(|arg| arg.id).collect(),
			index: 0,
			phase: 0,
			first: None,
			second: None,
		})
	}

	fn wires(&mut self, item: &CoherentInstruction) -> Result<Wires> {
		let mut wires = Wires::default();
		for (&input, result) in item.linear_operands.iter().zip(&item.linear_results) {
			let (wire, current) = self
				.live
				.iter_mut()
				.enumerate()
				.find(|(_, id)| **id == input)
				.ok_or(Error::Encoding("missing linear operand"))?;
			*current = result.id;
			wires.push(wire)?;
		}
		wires.suffix(&item.modifiers.controls)?;
		Ok(wires)
	}

	fn phases(&mut self, policy: NumericalPolicy) -> Result<()> {
		for term in self
			.def
			.body()
			.phase
			.iter()
			.skip(self.phase)
			.take_while(|term| term.before_instruction == self.index)
		{
			let value = self
				.bindings
				.angle(&term.angle)
				.map_err(|e| e.located(term.span))?;
			self.phase = self.phase.saturating_add(1);
			if !self.active || term.repeat.get() == 0 {
				continue;
			}
			let scalar = dense::gate(GateKind::GlobalPhase, [value, 0., 0.], policy)?;
			let factor = power(scalar, term.adjoint, term.repeat.get(), policy)?[(0, 0)];
			for col in 0..self.result.ncols() {
				for row in 0..self.result.nrows() {
					self.result[(row, col)] = dense::finite(self.result[(row, col)].mul(factor))?;
				}
			}
		}
		Ok(())
	}

	fn operation(&mut self, op: &Op, width: usize, policy: NumericalPolicy) -> Result<Matrix> {
		match op {
			Op::Gate { gate, angles } => {
				let mut parameters = [0.0; 3];
				for (value, angle) in parameters.iter_mut().zip(angles) {
					*value = self.bindings.angle(angle)?;
				}
				Ok(dense::gate(*gate, parameters, policy)?)
			}
			Op::Matrix { capture, .. } => {
				let op = self
					.def
					.matrix(*capture)
					.ok_or(Error::Encoding("matrix capture"))?;
				Ok(matrix::snapshot(op.view(), policy)?)
			}
			Op::Call(binding) => {
				let mut local = identity(width, policy)?;
				let child = self.first.take().ok_or(Error::Encoding("bound call"))?;
				Wires::of(binding.wires.iter().copied())?.apply(
					child.as_ref(),
					&mut local,
					policy,
				)?;
				Ok(local)
			}
			Op::Conjugation { outside, middle } => {
				// Evaluate V† A V on the complete operand tuple. Only after
				// composing these matrices do we embed it under outer controls.
				let mut local = identity(width, policy)?;
				let v = self.first.take().ok_or(Error::Encoding("outside"))?;
				let a = self.second.take().ok_or(Error::Encoding("middle"))?;
				let wires = Wires::of(outside.wires.iter().copied())?;
				wires.apply(v.as_ref(), &mut local, policy)?;
				Wires::of(middle.wires.iter().copied())?.apply(a.as_ref(), &mut local, policy)?;
				let inverse = matrix::snapshot(v.adjoint(), policy)?;
				wires.apply(inverse.as_ref(), &mut local, policy)?;
				Ok(local)
			}
			Op::Select {
				selector,
				zero,
				one,
			} => {
				let mut local = identity(width, policy)?;
				for (sign, binding, matrix) in [
					(ControlState::Zero, zero, self.first.take()),
					(ControlState::One, one, self.second.take()),
				] {
					let child = matrix.ok_or(Error::Encoding("select arm"))?;
					let mut wires = Wires::of(binding.wires.iter().copied())?;
					wires.control(*selector, sign)?;
					wires.apply(child.as_ref(), &mut local, policy)?;
				}
				Ok(local)
			}
			Op::Fence => Ok(identity(width, policy)?),
		}
	}
}

// An explicit stack keeps deeply nested calls off the process stack.
// Hold a first child's result only while computing a matching second one.
fn definition(
	root: RoutineDefinition<'_>,
	args: impl ExactSizeIterator<Item = Result<f64>>,
	active: bool,
	dimension: usize,
	policy: NumericalPolicy,
) -> Result<Matrix> {
	let mut budget = Budget::new(root.call_frames(), dimension, policy)?;
	let mut stack = Vec::new();
	stack
		.try_reserve_exact(root.call_frames())
		.map_err(|_| Error::Budget("dense frame stack"))?;
	stack.push(Frame::new(root, args, active, &mut budget, policy)?);
	loop {
		let frame = stack.last_mut().ok_or(Error::Encoding("routine stack"))?;
		frame.bindings.advance(frame.index)?;
		frame.phases(policy)?;
		let Some(item) = frame.def.body().instructions.get(frame.index) else {
			let done = stack.pop().ok_or(Error::Encoding("routine frame"))?;
			budget.leave(done.previous);
			let Some(parent) = stack.last_mut() else {
				return Ok(done.result);
			};
			if parent.first.is_none() {
				parent.first = Some(done.result);
			} else {
				parent.second = Some(done.result);
			}
			continue;
		};
		let ordinal =
			usize::from(frame.first.is_some()).saturating_add(usize::from(frame.second.is_some()));
		if let Some(child) = frame.def.child_at(frame.index, ordinal) {
			let binding = item
				.operation
				.bindings()
				.nth(ordinal)
				.ok_or(Error::Encoding("missing child binding"))?;
			let args = binding.angles.iter().map(|angle| {
				frame
					.bindings
					.angle(angle)
					.map_err(|e| e.located(item.span))
			});
			let next = Frame::new(
				child,
				args,
				frame.active && item.modifiers.repeat.get() != 0,
				&mut budget,
				policy,
			)?;
			stack.push(next);
			continue;
		}
		// The SSA results still name the same physical positions.
		let wires = frame.wires(item)?;
		// Zero power still validates bindings in order. Even a product
		// that would overflow in an active branch has no action here.
		if !frame.active || item.modifiers.repeat.get() == 0 {
			if let Op::Gate { angles, .. } = &item.operation {
				for angle in angles {
					frame
						.bindings
						.angle(angle)
						.map_err(|e| e.located(item.span))?;
				}
			}
			frame.first = None;
			frame.second = None;
			frame.index = frame.index.saturating_add(1);
			continue;
		}
		if matches!(item.operation, Op::Fence) {
			frame.index = frame.index.saturating_add(1);
			continue;
		}
		let local = frame
			.operation(&item.operation, wires.len(), policy)
			.map_err(|e| e.located(item.span))?;
		let action = power(
			local,
			item.modifiers.adjoint,
			item.modifiers.repeat.get(),
			policy,
		)?;
		wires.apply(action.as_ref(), &mut frame.result, policy)?;
		frame.index = frame.index.saturating_add(1);
	}
}
