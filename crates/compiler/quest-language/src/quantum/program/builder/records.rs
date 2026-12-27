//! Construction state shared by ordinary operations and finite calls.
//! Only the definition and operation payloads change at the public switch.
use super::{
	Angle, Control, Error, GateDefinitionId, OccurrenceId, ParameterId, ProgramLimits,
	ProvenanceGraph, QubitId, Result, RetainedStorage, SourceSpan, fresh_program_owner,
};
use crate::{
	Routine,
	quantum::model::StoredOccurrence as Occurrence,
	routine::{
		Coherent,
		finite::call::{Definition, Invocation},
	},
	semantic::CompileLimits,
};

#[derive(Debug)]
pub struct Records<D, O> {
	pub(in crate::quantum::program) owner: u64,
	pub(in crate::quantum::program) num_qubits: usize,
	pub(in crate::quantum::program) num_bits: usize,
	pub(in crate::quantum::program) parameters: Vec<String>,
	pub(in crate::quantum::program) occurrences: Vec<Occurrence<O>>,
	pub(in crate::quantum::program) definitions: Vec<(String, D)>,
	pub(in crate::quantum::program) explicit_edges: Vec<(OccurrenceId, OccurrenceId)>,
	pub(in crate::quantum::program) limits: ProgramLimits,
	pub(in crate::quantum::program) source: Option<SourceSpan>,
	pub(in crate::quantum::program) storage: RetainedStorage,
	pub(in crate::quantum::program) provenance: ProvenanceGraph,
	remaining: CompileLimits,
}

// Stage geometric growth for retained calls and definitions. A failed
// admission must release the proposed allocation as well as its charge.
struct Slot<'a, T> {
	rows: &'a mut Vec<T>,
	replacement: Option<Vec<T>>,
}

impl<'a, T> Slot<'a, T> {
	fn reserve(rows: &'a mut Vec<T>, budget: Option<&mut CompileLimits>) -> Result<Self> {
		let mut replacement = None;
		if rows.len() == rows.capacity() {
			if let Some(limits) = budget {
				let capacity = rows.len().checked_mul(2).ok_or(Error::StorageLimit)?.max(1);
				let bytes = capacity
					.checked_mul(size_of::<T>())
					.ok_or(Error::StorageLimit)?;
				limits.storage_bytes = limits
					.storage_bytes
					.checked_sub(bytes)
					.ok_or(Error::StorageLimit)?;
				let mut next = Vec::new();
				next.try_reserve_exact(capacity)
					.map_err(|_| Error::StorageLimit)?;
				replacement = Some(next);
			} else {
				rows.try_reserve(1)
					.map_err(|_| Error::Budget("operation allocation"))?;
			}
		}
		Ok(Self { rows, replacement })
	}
	fn commit(self, row: T) {
		if let Some(mut replacement) = self.replacement {
			replacement.append(self.rows);
			*self.rows = replacement;
		}
		self.rows.push(row);
	}
}

impl<D, O> Records<D, O> {
	pub(crate) fn with_limits(
		num_qubits: usize,
		num_bits: usize,
		limits: ProgramLimits,
	) -> Result<Self> {
		if num_qubits == 0 || num_qubits > limits.max_qubits {
			return Err(Error::Budget("qubit count"));
		}
		if num_bits > limits.max_bits {
			return Err(Error::Budget("classical bit count"));
		}
		let owner = fresh_program_owner()?;
		Ok(Self {
			owner,
			num_qubits,
			num_bits,
			parameters: vec![],
			occurrences: vec![],
			definitions: vec![],
			explicit_edges: vec![],
			limits,
			remaining: limits.compile,
			source: None,
			storage: RetainedStorage::default(),
			provenance: ProvenanceGraph::new(owner, num_qubits, num_bits),
		})
	}
	pub(crate) const fn qubit(&self, index: usize) -> Result<QubitId> {
		if index >= self.num_qubits {
			Err(Error::InvalidId)
		} else {
			Ok(QubitId {
				owner: self.owner,
				index,
			})
		}
	}
	pub(crate) fn set_source(&mut self, source: Option<SourceSpan>) {
		self.source = source;
	}
	pub(crate) fn parameter(&mut self, name: impl Into<String>) -> Result<ParameterId> {
		let name = name.into();
		if name.is_empty() || self.parameters.contains(&name) {
			return Err(Error::ParameterName);
		}
		if self.parameters.len() >= self.limits.max_operations {
			return Err(Error::Budget("parameter count"));
		}
		let id = ParameterId {
			owner: self.owner,
			index: self.parameters.len(),
		};
		self.parameters.push(name);
		self.provenance.parameter_count = self.parameters.len();
		Ok(id)
	}
	pub(in crate::quantum::program) fn next_definition(
		&self,
		name: &str,
	) -> Result<GateDefinitionId> {
		if name.is_empty()
			|| self
				.definitions
				.iter()
				.any(|(existing, _)| existing == name)
		{
			return Err(Error::ParameterName);
		}
		if self.definitions.len() >= self.limits.max_operations {
			return Err(Error::Budget("gate definitions"));
		}
		Ok(GateDefinitionId {
			owner: self.owner,
			index: self.definitions.len(),
		})
	}
	pub(in crate::quantum::program) fn push(
		&mut self,
		operation: O,
		mut charged: Option<CompileLimits>,
	) -> Result<OccurrenceId> {
		if self.occurrences.len() >= self.limits.max_operations {
			return Err(Error::Budget("operation count"));
		}
		let id = OccurrenceId {
			owner: self.owner,
			index: self.occurrences.len(),
		};
		let slot = Slot::reserve(&mut self.occurrences, charged.as_mut())?;
		let provenance = self
			.provenance
			.source(id, self.limits.max_provenance_bytes)?;
		slot.commit(Occurrence {
			id,
			provenance,
			source: self.source.clone(),
			operation,
		});
		if let Some(limits) = charged {
			self.remaining = limits;
		}
		Ok(id)
	}
	pub(crate) fn depend(&mut self, before: OccurrenceId, after: OccurrenceId) -> Result<()> {
		for id in [before, after] {
			if id.owner != self.owner || id.index >= self.occurrences.len() {
				return Err(Error::InvalidId);
			}
		}
		if self.explicit_edges.len() >= self.limits.max_dependencies {
			return Err(Error::Budget("dependency count"));
		}
		self.explicit_edges.push((before, after));
		Ok(())
	}
}

#[cfg_attr(
	not(test),
	expect(dead_code, reason = "awaits public finite operation switch")
)]
impl Records<Definition, Invocation> {
	pub(crate) fn define<K: Coherent>(
		&mut self,
		name: impl Into<String>,
		body: Routine<K>,
	) -> Result<GateDefinitionId> {
		let name = name.into();
		let id = self.next_definition(&name)?;
		let mut limits = self.remaining;
		limits.storage_bytes = limits
			.storage_bytes
			.checked_sub(name.capacity())
			.ok_or(Error::StorageLimit)?;
		let slot = Slot::reserve(&mut self.definitions, Some(&mut limits))?;
		let (definition, limits) = Definition::new(
			body.into(),
			&mut self.storage,
			self.limits.max_matrix_bytes,
			limits,
		)?;
		slot.commit((name, definition));
		self.remaining = limits;
		Ok(id)
	}
	pub(crate) fn call(
		&mut self,
		id: GateDefinitionId,
		arguments: &[QubitId],
		parameters: &[Angle],
		controls: &[Control],
	) -> Result<OccurrenceId> {
		if id.owner != self.owner {
			return Err(Error::InvalidId);
		}
		let (_, definition) = self.definitions.get(id.index).ok_or(Error::InvalidId)?;
		if self.occurrences.len() >= self.limits.max_operations {
			return Err(Error::Budget("operation count"));
		}
		let mut limits = self.remaining;
		if let Some(source) = &self.source {
			let bytes = source
				.source()
				.len()
				.checked_add(size_of::<[usize; 2]>())
				.ok_or(Error::StorageLimit)?;
			limits.storage_bytes = limits
				.storage_bytes
				.checked_sub(bytes)
				.ok_or(Error::StorageLimit)?;
		}
		let (call, limits) =
			definition.invoke(&self.provenance, arguments, controls, parameters, limits)?;
		self.push(call, Some(limits))
	}
}

#[cfg(test)]
impl super::super::region::Access for Invocation {
	fn qubits(&self) -> impl Iterator<Item = QubitId> + '_ {
		self.targets()
			.iter()
			.copied()
			.chain(self.controls().iter().map(|c| c.qubit()))
	}
	fn visit_classical_bits(
		&self,
		_: &mut impl FnMut(crate::quantum::BitId, crate::quantum::BitAccess),
	) {
	}
	fn stochastic(&self) -> bool {
		false
	}
}

#[cfg(test)]
impl Records<Definition, Invocation> {
	pub(crate) fn scheduled(&self) -> Result<Vec<&Occurrence<Invocation>>> {
		let order =
			super::super::region::Order::new(&self.occurrences, &self.explicit_edges, self.limits)?;
		order
			.schedule
			.into_iter()
			.map(|id| self.occurrences.get(id.index()).ok_or(Error::InvalidId))
			.collect()
	}
	pub(crate) const fn provenance(&self) -> &ProvenanceGraph {
		&self.provenance
	}
	pub(crate) const fn owner(&self) -> u64 {
		self.owner
	}
	pub(crate) fn bindings(
		&self,
		bindings: &[(ParameterId, f64)],
	) -> Result<crate::quantum::program::Bindings> {
		crate::quantum::program::Bindings::new(&self.provenance, self.limits, bindings)
	}
	pub(crate) fn invocation(&self, id: OccurrenceId) -> Result<&Invocation> {
		self.occurrences
			.get(id.index())
			.filter(|site| site.id == id)
			.map(|site| &site.operation)
			.ok_or(Error::InvalidId)
	}
}
