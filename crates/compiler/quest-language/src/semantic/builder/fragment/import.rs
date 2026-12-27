//! Stage only the new syntax and captures. A rejected append owns no part of the caller.
use super::{Bit, Budget, Builder, FiniteOperation as F, Local, Qubit, SemanticError};
use crate::{
	Angle, BoundAngleTarget, QuantumPayload,
	classical::{FloatWidth, ScalarValue},
	quantum::{
		Control, ControlState, Instruction, Operation, OracleFragment, QubitId, RetainedStorage,
	},
	rational::RBig,
	routine::finite::call::{BoundArgument, Invocation},
	semantic::declarations::Declaration,
	semantic::retained::sum,
	ssa::{RoutineId, SnapshotId},
	syntax::StatementKind,
};
use dashu_int::IBig;
use std::collections::BTreeMap;

/// Caller-owned values under construction. Scalar and exact entries use
/// the same positions. Quantum payloads have their own namespace.
#[doc(hidden)]
#[derive(Debug, Default)]
pub struct CaptureBank {
	pub scalars: Vec<ScalarValue>,
	pub exact: BTreeMap<usize, Angle>,
	pub quantum: BTreeMap<usize, QuantumPayload>,
	pub oracles: BTreeMap<usize, OracleFragment>,
}

impl Builder {
	/// Append one bound schedule with its actual values.
	/// # Errors
	/// Rejects foreign operands and exhausted construction limits.
	#[doc(hidden)]
	pub fn append_instructions(
		&mut self,
		bank: &mut CaptureBank,
		instructions: &[Instruction],
		qubits: &[Qubit],
		bits: &[Local<Bit<1>>],
	) -> Result<(), SemanticError> {
		if instructions.len() > self.expression_limits.nodes {
			return Err(SemanticError::budget("finite fragment operations"));
		}
		let mut append = Append::new(self, bank);
		append.budget.reserve::<F>(instructions.len())?;
		let mut body = Vec::with_capacity(instructions.len());
		for instruction in instructions {
			let depth = append.budget.0.call_depth.min(256);
			body.push(append.operation(
				instruction.id().owner(),
				instruction.operation(),
				instruction.angle_targets(),
				depth,
			)?);
		}
		append.commit(body, qubits, bits)
	}
}

pub(super) struct Append<'a> {
	caller: &'a mut Builder,
	bank: &'a mut CaptureBank,
	added: CaptureBank,
	budget: Budget,
	storage: RetainedStorage,
	declarations: Vec<(StatementKind, Declaration)>,
	#[cfg_attr(
		not(test),
		expect(dead_code, reason = "awaits public finite call variant")
	)]
	views: BTreeMap<(SnapshotId, RoutineId, bool), usize>,
}

impl<'a> Append<'a> {
	pub(super) fn new(caller: &'a mut Builder, bank: &'a mut CaptureBank) -> Self {
		Self {
			budget: Budget(caller.expression_limits),
			storage: RetainedStorage::default(),
			caller,
			bank,
			added: CaptureBank::default(),
			declarations: Vec::new(),
			views: BTreeMap::new(),
		}
	}
	pub(super) fn commit(
		mut self,
		body: Vec<F>,
		qubits: &[Qubit],
		bits: &[Local<Bit<1>>],
	) -> Result<(), SemanticError> {
		let statements = sum([self.declarations.len(), 1])?;
		self.budget.growth(&self.caller.statements, statements)?;
		self.budget
			.growth(&self.caller.imports, self.declarations.len())?;
		self.budget
			.growth(&self.bank.scalars, self.added.scalars.len())?;
		let statement = self.caller.fragment(body, qubits, bits, self.budget)?;
		// Grow once for the whole accepted batch, using the capacities admitted above.
		self.caller.statements.reserve(statements);
		self.caller.imports.reserve(self.declarations.len());
		for (syntax, handle) in self.declarations {
			self.caller.push(syntax);
			self.caller.imports.push(handle);
		}
		self.caller.push(statement);
		self.bank.scalars.extend(self.added.scalars);
		self.bank.exact.extend(self.added.exact);
		self.bank.quantum.extend(self.added.quantum);
		self.bank.oracles.extend(self.added.oracles);
		Ok(())
	}
	fn arguments<'s>(
		&mut self,
		count: usize,
		actuals: impl Iterator<Item = (f64, Option<&'s BoundAngleTarget>)>,
	) -> Result<Vec<usize>, SemanticError> {
		self.budget.visit(count)?;
		self.budget.reserve::<usize>(count)?;
		self.budget.growth(&self.added.scalars, count)?;
		self.added.scalars.reserve(count);
		let mut arguments = Vec::with_capacity(count);
		for (radians, target) in actuals {
			arguments.push(self.argument(radians, target)?);
		}
		Ok(arguments)
	}
	fn argument(
		&mut self,
		value: f64,
		target: Option<&BoundAngleTarget>,
	) -> Result<usize, SemanticError> {
		let index = sum([self.bank.scalars.len(), self.added.scalars.len()])?;
		self.added
			.scalars
			.push(ScalarValue::floating(FloatWidth::F64, value)?);
		let Some(target) = target else {
			return Ok(index);
		};
		// Validate denominators before a mutable schedule can reach Dashu.
		let coefficient = |numerator: &IBig, denominator: &IBig| {
			if denominator <= &IBig::ZERO {
				return Err(SemanticError::invalid("invalid finite angle denominator"));
			}
			Ok(RBig::from_parts_signed(
				numerator.clone(),
				denominator.clone(),
			))
		};
		if !matches!(target, BoundAngleTarget::DyadicRadians { .. }) {
			self.budget.index::<Angle>()?;
			// Allow simultaneous numerator/denominator conversion and the exact expression.
			let coefficients = target
				.coefficient_bytes()
				.map_err(|_| SemanticError::budget("finite angle storage"))?;
			self.budget.reserve::<[u8; 4]>(coefficients)?;
			self.budget.charge(1024)?;
		}
		let angle = match target {
			BoundAngleTarget::RationalPi {
				numerator,
				denominator,
			} => Angle::rational_pi(coefficient(numerator, denominator)?),
			BoundAngleTarget::AffinePi {
				radians_numerator,
				radians_denominator,
				pi_numerator,
				pi_denominator,
			} => Angle::affine(
				coefficient(radians_numerator, radians_denominator)?,
				coefficient(pi_numerator, pi_denominator)?,
			),
			BoundAngleTarget::DyadicRadians { bits } => {
				if *bits != value.to_bits() {
					return Err(SemanticError::invalid(
						"finite angle bits disagree with target",
					));
				}
				return Ok(index);
			}
		}
		.map_err(|_| SemanticError::budget("finite angle coefficients"))?;
		self.added.exact.insert(index, angle);
		Ok(index)
	}
	#[cfg_attr(
		not(test),
		expect(dead_code, reason = "awaits public finite call variant")
	)]
	pub(super) fn call(
		&mut self,
		owner: u64,
		call: &Invocation<BoundArgument>,
	) -> Result<F, SemanticError> {
		let handle = call
			.callee(owner)
			.map_err(|_| SemanticError::invalid("foreign finite invocation"))?;
		let key = call.identity();
		self.budget
			.visit(sum([1, call.targets().len(), call.controls().len()])?)?;
		self.budget.reserve::<usize>(call.targets().len())?;
		self.budget
			.reserve::<(usize, bool)>(call.controls().len())?;
		let arguments = self.arguments(
			call.arguments().len(),
			call.arguments()
				.map(|(radians, target)| (radians, Some(target))),
		)?;
		let declaration = if let Some(position) = self.views.get(&key) {
			*position
		} else {
			let position = sum([self.caller.imports.len(), self.declarations.len()])?;
			self.budget.0 = handle.reserve(&mut self.storage, self.budget.0)?;
			self.budget.growth(&self.declarations, 1)?;
			// The view key, name and positional angle names live until publication.
			self.budget.index::<(SnapshotId, RoutineId, bool)>()?;
			self.budget
				.reserve::<[u8; 64]>(sum([arguments.len(), 2])?)?;
			let name = format!("<finite {position}>");
			self.declarations.push(
				self.caller
					.gate_declaration(name, position, handle.clone())?,
			);
			self.views.insert(key, position);
			position
		};
		Ok(F::Call {
			declaration,
			arguments,
			targets: call.targets().iter().map(|q| q.index()).collect(),
			controls: call
				.controls()
				.iter()
				.map(|c| (c.qubit().index(), c.state() == ControlState::One))
				.collect(),
			adjoint: call.is_adjoint(),
			repeat: call.repeat(),
		})
	}
	fn payload(&mut self, payload: QuantumPayload) -> Result<usize, SemanticError> {
		self.budget.visit(payload.storage_walk_work())?;
		self.budget.charge(payload.storage_walk_bytes())?;
		let bytes = self
			.storage
			.payload(&payload)
			.map_err(|_| SemanticError::budget("finite payload storage"))?;
		self.budget.charge(bytes)?;
		self.budget.index::<QuantumPayload>()?;
		let index = sum([self.bank.quantum.len(), self.added.quantum.len()])?;
		self.added.quantum.insert(index, payload);
		Ok(index)
	}

	fn oracle(&mut self, fragment: &OracleFragment) -> Result<usize, SemanticError> {
		self.budget.visit(fragment.storage_walk_work())?;
		self.budget.charge(fragment.storage_walk_bytes())?;
		self.budget.index::<OracleFragment>()?;
		let bytes = self
			.storage
			.oracle(fragment)
			.map_err(|_| SemanticError::budget("finite oracle storage"))?;
		self.budget.charge(bytes)?;
		let capture = sum([self.bank.oracles.len(), self.added.oracles.len()])?;
		self.added.oracles.insert(capture, fragment.clone());
		Ok(capture)
	}
	fn check_operands(&mut self, owner: u64, operation: &Operation) -> Result<(), SemanticError> {
		self.budget.visit(1)?;
		if !matches!(operation, Operation::Conditional { .. }) {
			let operands = operation.operands();
			self.budget
				.visit(sum([operands.controls().len(), operands.targets().len()])?)?;
			if operands.qubits().any(|wire| wire.owner() != owner) {
				return Err(SemanticError::invalid("foreign finite qubit"));
			}
			self.budget.reserve::<usize>(operands.targets().len())?;
			self.budget
				.reserve::<(usize, bool)>(operands.controls().len())?;
		}
		if let Operation::Conditional { bit, .. } | Operation::Measure { bit, .. } = operation
			&& bit.owner() != owner
		{
			return Err(SemanticError::invalid("foreign finite bit"));
		}
		Ok(())
	}
	fn operation(
		&mut self,
		owner: u64,
		operation: &Operation,
		angles: &[Option<BoundAngleTarget>],
		depth: usize,
	) -> Result<F, SemanticError> {
		if depth == 0 {
			return Err(SemanticError::budget("finite fragment nesting"));
		}
		self.check_operands(owner, operation)?;
		let controls = |controls: &[Control]| {
			controls
				.iter()
				.map(|c| (c.qubit().index(), c.state() == ControlState::One))
				.collect()
		};
		let targets = |targets: &[QubitId]| targets.iter().map(|q| q.index()).collect();
		Ok(match operation {
			Operation::Gate {
				gate,
				targets: qs,
				controls: cs,
			} => F::Gate {
				gate: gate.kind(),
				arguments: self.arguments(
					gate.parameters().count(),
					gate.parameters()
						.enumerate()
						.map(|(i, value)| (value, angles.get(i).and_then(Option::as_ref))),
				)?,
				targets: targets(qs),
				controls: controls(cs),
			},
			Operation::GlobalPhase {
				radians,
				controls: cs,
			} => F::Gate {
				gate: crate::GateKind::GlobalPhase,
				arguments: self.arguments(
					1,
					std::iter::once((*radians, angles.first().and_then(Option::as_ref))),
				)?,
				targets: Vec::new(),
				controls: controls(cs),
			},
			Operation::Measure { qubit, bit } => F::Measure {
				qubit: qubit.index(),
				bit: bit.index(),
			},
			Operation::Reset { qubit } => F::Reset(qubit.index()),
			Operation::Barrier { qubits } => F::Barrier(targets(qubits)),
			Operation::Conditional {
				bit,
				expected,
				operation,
			} => {
				self.budget.reserve::<F>(1)?;
				F::Conditional {
					bit: bit.index(),
					expected: *expected,
					operation: Box::new(self.operation(
						owner,
						operation,
						angles,
						depth.saturating_sub(1),
					)?),
				}
			}
			Operation::Oracle {
				fragment,
				targets: qs,
				controls: cs,
			} => F::Oracle {
				capture: self.oracle(fragment)?,
				targets: targets(qs),
				controls: controls(cs),
			},
			Operation::Numerical {
				matrix,
				targets: qs,
				controls: cs,
			} => {
				let capture = self.payload(QuantumPayload::Matrix {
					matrix: matrix.clone(),
					control_states: cs.iter().map(|c| c.state() == ControlState::One).collect(),
				})?;
				F::Payload {
					capture,
					operands: cs
						.iter()
						.map(|c| c.qubit().index())
						.chain(qs.iter().map(|q| q.index()))
						.collect(),
				}
			}
			Operation::Channel {
				channel,
				targets: qs,
			} => {
				let capture = self.payload(QuantumPayload::Channel(channel.clone()))?;
				F::Payload {
					capture,
					operands: targets(qs),
				}
			}
		})
	}
}
