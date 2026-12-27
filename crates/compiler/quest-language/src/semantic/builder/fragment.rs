//! Finite semantic insertion checks lexical handle ownership before publication.
use super::{Bit, Builder, E, Local, Qubit, S, SemanticError, expression};
use crate::semantic::{
	CompileLimits,
	finite::FiniteOperation,
	retained::{Heap, sum},
};
use crate::syntax::Expression;
mod import;
pub use import::CaptureBank;
impl Builder {
	/// Append typed finite operations. Full SSA type, effect and alias checks run at finish.
	/// # Errors
	/// Rejects foreign handles, excessive operation counts and nesting.
	pub fn append_finite_fragment(
		&mut self,
		operations: Vec<FiniteOperation>,
		qubits: &[Qubit],
		bits: &[Local<Bit<1>>],
	) -> Result<(), SemanticError> {
		if operations.len() > self.expression_limits.nodes {
			return Err(SemanticError::budget("finite fragment operations"));
		}
		let mut budget = Budget(self.expression_limits);
		for operation in &operations {
			operation.check_depth(self.expression_limits.call_depth.min(256))?;
		}
		budget.charge(operations.heap()?)?;
		budget.growth(&self.statements, 1)?;
		let statement = self.fragment(operations, qubits, bits, budget)?;
		self.push(statement);
		Ok(())
	}
	fn fragment(
		&self,
		operations: Vec<FiniteOperation>,
		qubits: &[Qubit],
		bits: &[Local<Bit<1>>],
		mut budget: Budget,
	) -> Result<S, SemanticError> {
		for q in qubits {
			self.check(q.owner)?;
		}
		for b in bits {
			self.check(b.owner)?;
		}
		budget.reserve::<Expression>(sum([qubits.len(), bits.len()])?)?;
		for q in qubits {
			budget.charge(q.expression.heap()?)?;
		}
		for bit in bits {
			budget.charge(bit.name.len())?;
		}
		Ok(S::Finite {
			operations,
			qubits: qubits.iter().map(|q| q.expression.clone()).collect(),
			bits: bits
				.iter()
				.map(|b| expression(E::Name(b.name.clone())))
				.collect(),
		})
	}
}

#[cfg(test)]
mod tests;

/// Each append admits its additions and any overlapping reallocation.
/// Finishing subsequently admits the entire program and its linked owners.
struct Budget(CompileLimits);

impl Budget {
	fn visit(&mut self, count: usize) -> Result<(), SemanticError> {
		self.0.nodes = self
			.0
			.nodes
			.checked_sub(count)
			.ok_or_else(|| SemanticError::budget("finite append work"))?;
		Ok(())
	}
	fn charge(&mut self, bytes: usize) -> Result<(), SemanticError> {
		self.0.storage_bytes = self
			.0
			.storage_bytes
			.checked_sub(bytes)
			.ok_or_else(|| SemanticError::budget("finite append storage"))?;
		Ok(())
	}
	fn reserve<T>(&mut self, count: usize) -> Result<(), SemanticError> {
		self.charge(
			count
				.checked_mul(size_of::<T>())
				.ok_or_else(|| SemanticError::budget("finite append size"))?,
		)
	}
	fn growth<T>(&mut self, live: &Vec<T>, added: usize) -> Result<(), SemanticError> {
		let required = sum([live.len(), added])?;
		if required > live.capacity() {
			let capacity = required
				.max(sum([live.capacity(), live.capacity()])?)
				.max(4);
			self.reserve::<T>(sum([capacity, live.capacity()])?)?;
		}
		Ok(())
	}
	// One conservative B-tree node in both the staged and committed maps.
	fn index<T>(&mut self) -> Result<(), SemanticError> {
		self.reserve::<(usize, T)>(22)?;
		self.reserve::<usize>(32)
	}
}
