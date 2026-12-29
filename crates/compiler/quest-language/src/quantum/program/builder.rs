//! Finite quantum region builder enforcing operand, matrix, oracle, and edge invariants.
use super::{ProgramLimits, QuantumRegion, UnitaryCircuit, snapshot::fresh_program_owner};
use crate::{
	angle::{Angle, ParameterId},
	matrix::{KrausChannel, MatrixPolicy, NumericalOperator},
	quantum::{
		BitId, Control, Error, Gate, GateDefinitionId, OccurrenceId, OracleFragment,
		ProvenanceGraph, QubitId, Result, RetainedStorage, SourceSpan,
		evidence::RecordedId,
		model::{Occurrence, SemanticOperation, remap_operands},
	},
};
use std::{
	collections::{BTreeMap, BTreeSet},
	sync::Arc,
};

mod records;
pub use records::Records;

#[derive(Debug)]
pub struct QuantumRegionBuilder {
	pub(super) records: Records<UnitaryCircuit, SemanticOperation>,
}
impl QuantumRegionBuilder {
	/// # Errors
	/// Rejects dimensions or ranges outside their supported bounds.
	pub fn new(num_qubits: usize, num_bits: usize) -> Result<Self> {
		Self::with_limits(num_qubits, num_bits, ProgramLimits::default())
	}
	/// # Errors
	/// Rejects dimensions that exceed the supplied program limits.
	pub fn with_limits(num_qubits: usize, num_bits: usize, limits: ProgramLimits) -> Result<Self> {
		Ok(Self {
			records: Records::with_limits(num_qubits, num_bits, limits)?,
		})
	}
	#[must_use]
	pub const fn num_qubits(&self) -> usize {
		self.records.num_qubits
	}
	#[must_use]
	pub const fn num_bits(&self) -> usize {
		self.records.num_bits
	}
	/// # Errors
	/// Rejects an index outside this program's qubit range.
	pub const fn qubit(&self, index: usize) -> Result<QubitId> {
		self.records.qubit(index)
	}
	/// # Errors
	/// Rejects an index outside this program's classical bit range.
	pub const fn bit(&self, index: usize) -> Result<BitId> {
		if index >= self.records.num_bits {
			Err(Error::InvalidId)
		} else {
			Ok(BitId {
				owner: self.records.owner,
				index,
			})
		}
	}
	/// # Errors
	/// Rejects empty or duplicate names and exhausted parameter limits.
	pub fn parameter(&mut self, name: impl Into<String>) -> Result<ParameterId> {
		self.records.parameter(name)
	}
	pub fn set_source(&mut self, source: Option<SourceSpan>) {
		self.records.set_source(source);
	}
	/// Definitions contain complete immutable unitary programs. Forward or
	/// recursive references cannot be constructed; calls expand transactionally.
	/// # Errors
	/// Rejects duplicate names or a definition exceeding the program limits.
	pub fn define(
		&mut self,
		name: impl Into<String>,
		body: UnitaryCircuit,
	) -> Result<GateDefinitionId> {
		let name = name.into();
		let id = self.records.next_definition(&name)?;
		self.records.definitions.push((name, body));
		Ok(id)
	}
	/// Append one retained shared oracle occurrence.
	/// # Errors
	/// Rejects invalid operands, arity and exhausted occurrence limits.
	pub fn oracle(
		&mut self,
		fragment: &OracleFragment,
		targets: &[QubitId],
		controls: &[Control],
	) -> Result<OccurrenceId> {
		fragment.check_operands(targets, controls)?;
		let controls = self.operands(targets, controls)?;
		let mut staged = self.records.storage.stage();
		staged.oracle(fragment)?;
		let pending = staged.finish(self.records.limits.max_matrix_bytes)?;
		let id = self.push(SemanticOperation::Oracle {
			fragment: fragment.clone(),
			targets: targets.into(),
			controls,
		})?;
		self.records.storage.commit(pending);
		Ok(id)
	}
	/// # Errors
	/// Rejects invalid identifiers, arity or parameter mismatches, overlapping operands, and exhausted expansion limits.
	#[expect(
		clippy::too_many_lines,
		reason = "Definition expansion validates and stages a single transactional append"
	)]
	pub fn call(
		&mut self,
		definition: GateDefinitionId,
		arguments: &[QubitId],
		parameters: &[Angle],
		controls: &[Control],
	) -> Result<Vec<OccurrenceId>> {
		if definition.owner != self.records.owner {
			return Err(Error::InvalidId);
		}
		let (_, body) = self
			.records
			.definitions
			.get(definition.index)
			.ok_or(Error::InvalidId)?;
		let body = body.program();
		if arguments.len() != body.num_qubits {
			return Err(Error::Arity {
				expected: body.num_qubits,
				actual: arguments.len(),
			});
		}
		if parameters.len() != body.parameters.len() {
			return Err(Error::Binding);
		}
		self.operands(arguments, controls)?;
		for a in parameters {
			self.check_angle(a)?;
		}
		if self
			.records
			.occurrences
			.len()
			.checked_add(body.occurrences.len())
			.ok_or(Error::Budget("definition expansion"))?
			> self.records.limits.max_operations
		{
			return Err(Error::Budget("definition expansion"));
		}
		if self
			.records
			.explicit_edges
			.len()
			.checked_add(body.explicit_edges.len())
			.ok_or(Error::Budget("dependency count"))?
			> self.records.limits.max_dependencies
		{
			return Err(Error::Budget("dependency count"));
		}
		let bindings: BTreeMap<_, _> = body
			.parameters()
			.zip(parameters)
			.map(|((id, _), angle)| (id, angle.clone()))
			.collect();
		let ordered: BTreeMap<_, _> = body.occurrences.iter().map(|o| (o.id, o)).collect();
		let mut expanded = Vec::with_capacity(body.occurrences.len());
		for id in body.schedule() {
			let o = ordered.get(id).ok_or(Error::InvalidId)?;
			let mapped = remap_operands(o.operation.operands(), arguments, controls)?;
			let operation = match &o.operation {
				SemanticOperation::Gate { gate, .. } => self.gate_operation(
					gate.substitute(&bindings, self.records.owner)?,
					&mapped.targets,
					&mapped.controls,
				)?,
				SemanticOperation::GlobalPhase { angle, .. } => SemanticOperation::GlobalPhase {
					angle: angle.substitute(&bindings, self.records.owner)?,
					controls: self.operands(&[], &mapped.controls)?,
				},
				SemanticOperation::Barrier { .. } => SemanticOperation::Barrier {
					qubits: mapped.scope(),
				},
				_ => return Err(Error::NotUnitary),
			};
			expanded.push((
				operation,
				self.records.source.clone().or_else(|| o.source.clone()),
			));
		}
		let mapped: BTreeMap<_, _> = body
			.schedule()
			.iter()
			.enumerate()
			.map(|(offset, id)| {
				Ok((
					*id,
					OccurrenceId {
						owner: self.records.owner,
						index: self
							.records
							.occurrences
							.len()
							.checked_add(offset)
							.ok_or(Error::Budget("definition expansion"))?,
					},
				))
			})
			.collect::<Result<BTreeMap<_, _>>>()?;
		let explicit_edges = body
			.explicit_edges
			.iter()
			.map(|(a, b)| {
				Ok((
					*mapped.get(a).ok_or(Error::InvalidId)?,
					*mapped.get(b).ok_or(Error::InvalidId)?,
				))
			})
			.collect::<Result<Vec<_>>>()?;
		let ids = (0..expanded.len())
			.map(|offset| {
				Ok(OccurrenceId {
					owner: self.records.owner,
					index: self
						.records
						.occurrences
						.len()
						.checked_add(offset)
						.ok_or(Error::Budget("definition expansion"))?,
				})
			})
			.collect::<Result<Vec<_>>>()?;
		self.records
			.occurrences
			.try_reserve(expanded.len())
			.map_err(|_| Error::Budget("definition allocation"))?;
		self.records
			.explicit_edges
			.try_reserve(explicit_edges.len())
			.map_err(|_| Error::Budget("definition allocation"))?;
		let histories = self
			.records
			.provenance
			.sources(&ids, self.records.limits.max_provenance_bytes)?;
		for ((&id, provenance), (operation, source)) in ids.iter().zip(histories).zip(expanded) {
			self.records.occurrences.push(Occurrence {
				id,
				provenance,
				source,
				operation,
			});
		}
		self.records.explicit_edges.extend(explicit_edges);
		Ok(ids)
	}
	pub(super) const fn check_qubit(&self, q: QubitId) -> Result<()> {
		let in_bounds = q.index < self.records.num_qubits;
		if in_bounds && q.owner == self.records.owner {
			Ok(())
		} else {
			Err(Error::InvalidId)
		}
	}
	pub(super) const fn check_bit(&self, b: BitId) -> Result<()> {
		let in_bounds = b.index < self.records.num_bits;
		if in_bounds && b.owner == self.records.owner {
			Ok(())
		} else {
			Err(Error::InvalidId)
		}
	}
	pub(super) fn check_angle(&self, a: &Angle) -> Result<()> {
		let ids = a.parameters()?;
		if ids
			.iter()
			.any(|x| x.owner != self.records.owner || x.index >= self.records.parameters.len())
		{
			Err(Error::InvalidId)
		} else {
			Ok(())
		}
	}
	pub(super) fn operands(
		&self,
		targets: &[QubitId],
		controls: &[Control],
	) -> Result<Arc<[Control]>> {
		let mut used = BTreeSet::new();
		for q in targets
			.iter()
			.copied()
			.chain(controls.iter().map(|c| c.qubit()))
		{
			self.check_qubit(q)?;
			if !used.insert(q) {
				return Err(Error::DuplicateOperand);
			}
		}
		let mut controls = controls.to_vec();
		controls.sort();
		Ok(controls.into())
	}
	pub(super) fn gate_operation(
		&self,
		gate: Gate,
		targets: &[QubitId],
		controls: &[Control],
	) -> Result<SemanticOperation> {
		if gate.arity() != targets.len() {
			return Err(Error::Arity {
				expected: gate.arity(),
				actual: targets.len(),
			});
		}
		let controls = self.operands(targets, controls)?;
		for angle in gate.angles() {
			self.check_angle(angle)?;
		}
		Ok(SemanticOperation::Gate {
			gate,
			targets: targets.into(),
			controls,
		})
	}
	fn push(&mut self, operation: SemanticOperation) -> Result<OccurrenceId> {
		self.records.push(operation, None)
	}
	/// # Errors
	/// Rejects invalid identifiers, gate arity, angles, overlapping operands, or exhausted operation limits.
	pub fn gate(
		&mut self,
		gate: Gate,
		targets: &[QubitId],
		controls: &[Control],
	) -> Result<OccurrenceId> {
		let operation = self.gate_operation(gate, targets, controls)?;
		self.push(operation)
	}
	/// # Errors
	/// Rejects invalid condition or gate operands, angles, arity, or exhausted operation limits.
	pub fn gate_if(
		&mut self,
		bit: BitId,
		expected: bool,
		gate: Gate,
		targets: &[QubitId],
		controls: &[Control],
	) -> Result<OccurrenceId> {
		self.check_bit(bit)?;
		let operation = Box::new(self.gate_operation(gate, targets, controls)?);
		self.push(SemanticOperation::Conditional {
			bit,
			expected,
			operation,
		})
	}
	/// # Errors
	/// Rejects invalid angles, control identifiers, duplicate controls, or exhausted operation limits.
	pub fn global_phase(&mut self, angle: Angle, controls: &[Control]) -> Result<OccurrenceId> {
		self.check_angle(&angle)?;
		let controls = self.operands(&[], controls)?;
		self.push(SemanticOperation::GlobalPhase { angle, controls })
	}
	/// # Errors
	/// Rejects invalid qubit or bit identifiers and exhausted operation limits.
	pub fn measure(&mut self, qubit: QubitId, bit: BitId) -> Result<OccurrenceId> {
		self.check_qubit(qubit)?;
		self.check_bit(bit)?;
		self.push(SemanticOperation::Measure { qubit, bit })
	}
	/// # Errors
	/// Rejects an invalid qubit identifier or exhausted operation limits.
	pub fn reset(&mut self, qubit: QubitId) -> Result<OccurrenceId> {
		self.check_qubit(qubit)?;
		self.push(SemanticOperation::Reset { qubit })
	}
	/// An empty scope is a whole-register barrier.
	/// # Errors
	/// Rejects invalid or duplicate qubits and exhausted operation limits.
	pub fn barrier(&mut self, qubits: &[QubitId]) -> Result<OccurrenceId> {
		let qubits = if qubits.is_empty() {
			(0..self.records.num_qubits)
				.map(|i| self.qubit(i))
				.collect::<Result<Vec<_>>>()?
		} else {
			qubits.to_vec()
		};
		self.operands(&qubits, &[])?;
		self.push(SemanticOperation::Barrier {
			qubits: qubits.into(),
		})
	}
	/// # Errors
	/// Rejects operand or matrix dimensions, invalid identifiers, and exhausted resource limits.
	pub fn numerical(
		&mut self,
		matrix: NumericalOperator,
		targets: &[QubitId],
		controls: &[Control],
	) -> Result<OccurrenceId> {
		if matrix.num_qubits() != targets.len() {
			return Err(Error::Arity {
				expected: matrix.num_qubits(),
				actual: targets.len(),
			});
		}
		let controls = self.operands(targets, controls)?;
		let mut staged = self.records.storage.stage();
		staged.matrix(&matrix)?;
		let pending = staged.finish(self.records.limits.max_matrix_bytes)?;
		let id = self.push(SemanticOperation::Numerical {
			matrix,
			targets: targets.into(),
			controls,
		})?;
		self.records.storage.commit(pending);
		Ok(id)
	}
	/// # Errors
	/// Rejects invalid operands, Kraus dimensions, completeness tolerance, or exhausted resource limits.
	pub fn channel(
		&mut self,
		kraus: Vec<NumericalOperator>,
		targets: &[QubitId],
		tolerance: f64,
	) -> Result<OccurrenceId> {
		self.operands(targets, &[])?;
		// Refuse the wrong interface before staging or computing the Gram sum.
		let first = kraus.first().ok_or(Error::MatrixShape)?;
		if first.num_qubits() != targets.len() {
			return Err(Error::Arity {
				expected: first.num_qubits(),
				actual: targets.len(),
			});
		}
		let mut staged = self.records.storage.stage();
		for matrix in &kraus {
			staged.matrix(matrix)?;
		}
		let pending = staged.finish(self.records.limits.max_matrix_bytes)?;
		let channel = KrausChannel::from_admitted_inputs(
			kraus,
			tolerance,
			MatrixPolicy {
				max_bytes: pending.remaining,
			},
		)?;
		let id = self.push(SemanticOperation::Channel {
			channel,
			targets: targets.into(),
		})?;
		self.records.storage.commit(pending);
		Ok(id)
	}
	/// Adds an explicit order constraint. Acyclicity is established at finish.
	/// # Errors
	/// Rejects occurrence identifiers that do not belong to this program or exhausted dependency limits.
	pub fn depend(&mut self, before: OccurrenceId, after: OccurrenceId) -> Result<()> {
		self.records.depend(before, after)
	}
	/// # Errors
	/// Rejects cyclic dependencies or invalid retained identifiers.
	pub fn finish(self) -> Result<QuantumRegion> {
		// The occurrences own all handles. Reconstruction builds a fresh index.
		drop(self.records.storage);
		drop(self.records.definitions);
		QuantumRegion::from_parts(
			self.records.owner,
			self.records.num_qubits,
			self.records.num_bits,
			self.records.parameters,
			self.records.occurrences,
			self.records.explicit_edges,
			self.records.limits,
			Arc::new(self.records.provenance),
		)
	}
}

macro_rules! resolve_record {
	($id:ident, $($limit:tt)+) => {
		impl RecordedId<$id> {
			/// Look up a recorded identity in its original live builder.
			/// # Errors
			/// Rejects a foreign owner or an index outside the allocated range.
			pub const fn resolve(self, builder: &QuantumRegionBuilder) -> Result<$id> {
				if self.owner != builder.records.owner || self.index >= builder.records.$($limit)+ {
					return Err(Error::InvalidId);
				}
				Ok($id { owner: builder.records.owner, index: self.index })
			}
		}
	};
}
resolve_record!(QubitId, num_qubits);
resolve_record!(BitId, num_bits);
resolve_record!(ParameterId, parameters.len());
resolve_record!(GateDefinitionId, definitions.len());
resolve_record!(OccurrenceId, occurrences.len());

#[cfg(test)]
mod tests;
