//! Checked finite lowering for backends that require a coherent transaction.
use crate::{
	Angle, BoundRegion, Control, ControlState, Error, Executable, Gate, GateAction, LanguageError,
	Operation, OracleFragment, Program, QuantumPayload, QuantumRegionBuilder, StructuredResources,
};
use quest_language::{
	classical::ScalarValue,
	ssa,
	vm::{self, QuantumBackend},
};
use std::collections::BTreeMap;

struct Recorder<'a> {
	builder: QuantumRegionBuilder,
	num_qubits: usize,
	payloads: &'a BTreeMap<usize, QuantumPayload>,
	oracles: &'a BTreeMap<usize, OracleFragment>,
	remaining_bytes: usize,
}
impl Recorder<'_> {
	fn admit_operation(&mut self) -> crate::Result<()> {
		// Covers geometric vector capacity, semantic/bound/plan operation copies,
		// operand copies, per-wire dependency edges and provenance nodes. Immutable
		// oracle/matrix bodies are covered once by the initial IR reservation.
		let bytes = self
			.num_qubits
			.checked_mul(256)
			.and_then(|n| n.checked_add(4096))
			.ok_or(Error::Budget("coherent region storage"))?;
		self.remaining_bytes = self
			.remaining_bytes
			.checked_sub(bytes)
			.ok_or(Error::Budget("coherent region storage"))?;
		Ok(())
	}
	fn targets(&self, targets: &[usize]) -> crate::Result<Vec<crate::QubitId>> {
		targets.iter().map(|q| self.builder.qubit(*q)).collect()
	}
	fn controls(&self, controls: &[vm::QuantumControl]) -> crate::Result<Vec<Control>> {
		controls
			.iter()
			.map(|c| {
				Ok(Control::new(
					self.builder.qubit(c.qubit)?,
					if c.positive {
						ControlState::One
					} else {
						ControlState::Zero
					},
				))
			})
			.collect()
	}
	fn oracle(&mut self, request: vm::OracleRequest<'_>) -> crate::Result<()> {
		self.admit_operation()?;
		let fragment = self.oracles.get(&request.capture).ok_or(Error::InvalidId)?;
		let targets = self.targets(request.targets)?;
		let controls = self.controls(request.controls)?;
		self.builder.oracle(
			&if request.adjoint {
				fragment.adjoint()
			} else {
				fragment.clone()
			},
			&targets,
			&controls,
		)?;
		Ok(())
	}
	fn payload(&mut self, capture: usize, wires: &[usize]) -> crate::Result<()> {
		self.admit_operation()?;
		match self.payloads.get(&capture).ok_or(Error::InvalidId)? {
			QuantumPayload::Matrix {
				matrix,
				control_states,
			} => {
				let (control_wires, target_wires) = wires.split_at(control_states.len());
				let controls = control_wires
					.iter()
					.zip(control_states.iter())
					.map(|(q, positive)| {
						Ok(Control::new(
							self.builder.qubit(*q)?,
							if *positive {
								ControlState::One
							} else {
								ControlState::Zero
							},
						))
					})
					.collect::<crate::Result<Vec<_>>>()?;
				self.builder
					.numerical(matrix.clone(), &self.targets(target_wires)?, &controls)?;
			}
			QuantumPayload::Channel { .. } => return Err(Error::NotUnitary),
		}
		Ok(())
	}
}
impl QuantumBackend for Recorder<'_> {
	type Error = Error;
	const PAYLOAD: Option<vm::PayloadHandler<Self>> = Some(Self::payload);
	const ORACLE: Option<vm::OracleHandler<Self>> = Some(Self::oracle);

	fn apply_gate(&mut self, request: vm::GateRequest<'_>) -> crate::Result<()> {
		self.admit_operation()?;
		let controls = self.controls(request.controls)?;
		match request.action()? {
			GateAction::Gate(gate) => {
				let targets = self.targets(request.targets)?;
				self.builder
					.gate(Gate::from_bound(&gate)?, &targets, &controls)?;
			}
			GateAction::GlobalPhase(radians) => {
				self.builder
					.global_phase(Angle::radians(radians)?, &controls)?;
			}
		}
		Ok(())
	}
	fn measure(&mut self, _: usize) -> crate::Result<bool> {
		Err(Error::NotUnitary)
	}
	fn reset(&mut self, _: usize) -> crate::Result<()> {
		Err(Error::NotUnitary)
	}
	fn barrier(&mut self, qubits: &[usize]) -> crate::Result<()> {
		self.admit_operation()?;
		self.builder.barrier(&self.targets(qubits)?)?;
		Ok(())
	}
}

/// Lower verified structured parts directly into a coherent `BoundRegion`.
///
/// # Errors
/// Rejects unsupported effects, invalid operands, or exhausted resource limits.
#[expect(
	clippy::too_many_arguments,
	reason = "Shared coherent lowering seam for Program<Executable> and TargetProgram without re-wrapping"
)]
pub fn coherent_region_from_parts(
	num_qubits: usize,
	ssa: &ssa::VerifiedProgram,
	captures: &[ScalarValue],
	payloads: &BTreeMap<usize, QuantumPayload>,
	oracles: &BTreeMap<usize, OracleFragment>,
	resources: StructuredResources,
	interpreter: vm::InterpreterLimits,
	region: crate::ProgramLimits,
	max_bytes: usize,
) -> Result<BoundRegion, LanguageError> {
	let initial_bytes = resources
		.ir_bytes
		.checked_mul(4)
		.and_then(|n| n.checked_add(num_qubits.checked_mul(512)?))
		.and_then(|n| n.checked_add(4096))
		.ok_or(Error::Budget("coherent region storage"))?;
	let remaining_bytes = max_bytes
		.checked_sub(initial_bytes)
		.ok_or(Error::Budget("coherent region storage"))?;
	if ssa
		.slots()
		.iter()
		.any(|slot| slot.interface == ssa::Interface::Input)
	{
		return Err(LanguageError::Unsupported("collective runtime inputs"));
	}
	for block in ssa.blocks() {
		if matches!(block.terminator, Some(ssa::Terminator::Branch { .. })) {
			return Err(LanguageError::Unsupported(
				"collective classical control flow",
			));
		}
		for instruction in &block.instructions {
			if matches!(instruction.kind, ssa::InstructionKind::Measure { .. }) {
				return Err(Error::NotUnitary.into());
			}
		}
	}
	if ssa.reachable_reset() {
		return Err(Error::NotUnitary.into());
	}
	if ssa
		.reachable_payloads()
		.iter()
		.filter_map(|id| payloads.get(id))
		.any(|payload| matches!(payload, QuantumPayload::Channel { .. }))
	{
		return Err(Error::NotUnitary.into());
	}
	let mut recorder = Recorder {
		builder: QuantumRegionBuilder::with_limits(num_qubits, 0, region)?,
		num_qubits,
		payloads,
		oracles,
		remaining_bytes,
	};
	vm::Interpreter::new(interpreter)
		.run(ssa, &mut recorder, &vm::RunInputs::default(), captures)
		.map_err(|_| LanguageError::Unsupported("collective static execution failed"))?;
	recorder.builder.finish()?.bind(&[]).map_err(Into::into)
}

impl Program<Executable> {
	/// Lower a closed coherent program into a finite backend transaction.
	/// Input interfaces, classical branching, measurements, reachable reset and
	/// reachable channels are rejected.
	/// # Errors
	/// Rejects invalid semantic candidates, incompatible interfaces, and configured resource limits.
	pub fn try_coherent_region(&self) -> Result<BoundRegion, LanguageError> {
		self.try_coherent_region_with_limits(
			vm::InterpreterLimits::default(),
			crate::ProgramLimits::default(),
			64 * 1024 * 1024,
		)
	}
	/// Lower a closed coherent program with explicit replay and finite-region budgets.
	/// # Errors
	/// Rejects effects, unresolved input, traps, and either resource budget before publication.
	pub fn try_coherent_region_with_limits(
		&self,
		interpreter: vm::InterpreterLimits,
		region: crate::ProgramLimits,
		max_bytes: usize,
	) -> Result<BoundRegion, LanguageError> {
		let region = coherent_region_from_parts(
			self.num_qubits(),
			self.ssa(),
			self.captures(),
			self.quantum_payloads(),
			self.oracle_captures(),
			self.resources(),
			interpreter,
			region,
			max_bytes,
		)?;
		// Imported finite source keeps its exact targets and complete provenance when no compiler
		// transformation has changed the executable snapshot.
		if let Some(origin) = self.verified_ref().current_finite_origin() {
			if origin.instructions().iter().any(|instruction| {
				matches!(
					instruction.operation(),
					Operation::Measure { .. }
						| Operation::Reset { .. }
						| Operation::Channel { .. }
						| Operation::Conditional { .. }
				)
			}) {
				return Err(Error::NotUnitary.into());
			}
			return Ok(origin.clone());
		}
		Ok(region)
	}
}

#[cfg(test)]
mod admission_tests {
	use super::*;
	#[test]
	fn coherent_replay_respects_aggregate_region_storage() {
		let program = Program::parse("qubit q; h q;", "bounded collective")
			.unwrap()
			.compile()
			.unwrap();
		assert!(
			program
				.try_coherent_region_with_limits(
					vm::InterpreterLimits::default(),
					crate::ProgramLimits::default(),
					1
				)
				.is_err()
		);
		assert!(
			program
				.try_coherent_region_with_limits(
					vm::InterpreterLimits::default(),
					crate::ProgramLimits::default(),
					1024 * 1024
				)
				.is_ok()
		);
		let expanded = Program::parse("qubit q; pow(1000) @ h q;", "bounded expansion")
			.unwrap()
			.compile()
			.unwrap();
		assert!(
			expanded
				.try_coherent_region_with_limits(
					vm::InterpreterLimits::default(),
					crate::ProgramLimits::default(),
					512 * 1024
				)
				.is_err()
		);
		assert!(
			expanded
				.try_coherent_region_with_limits(
					vm::InterpreterLimits::default(),
					crate::ProgramLimits::default(),
					8 * 1024 * 1024
				)
				.is_ok()
		);
	}
}
