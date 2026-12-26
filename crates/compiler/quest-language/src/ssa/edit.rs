//! Bounded edits of independently verified candidates.
use super::{Block, LinearId, LinearType, LinearValue, Program, ProgramId, Value, ValueId, verify};
use crate::{
	semantic::retained::{Heap as _, sum},
	semantic::{CompileLimits, SemanticError},
	ssa::{BlockId, Interface, OracleId, Region, RegionId, Slot, SlotId, Terminator, Type},
};

/// An edit-local identity allocator. Its outputs are unverified values.
///
/// Use one allocator per candidate transaction and publish only through `Program::verify`.
/// Two transactions derived from the same source must not be merged without verification.
#[derive(Debug)]
pub struct ValueAllocator {
	owner: ProgramId,
	next: usize,
	linear: usize,
	remaining: usize,
	limit: usize,
}
impl ValueAllocator {
	pub(super) fn new(
		owner: ProgramId,
		classical: impl Iterator<Item = ValueId>,
		linear: impl Iterator<Item = LinearId>,
		limits: CompileLimits,
	) -> Result<Self, SemanticError> {
		fn scan(mut indices: impl Iterator<Item = usize>) -> Result<(usize, usize), SemanticError> {
			indices.try_fold((0usize, 0usize), |(next, count), index| {
				let next = next.max(
					index
						.checked_add(1)
						.ok_or_else(|| SemanticError::budget("SSA edit identity overflow"))?,
				);
				let count = count
					.checked_add(1)
					.ok_or_else(|| SemanticError::budget("SSA value count overflow"))?;
				Ok((next, count))
			})
		}
		let (next, classical_count) = scan(classical.map(ValueId::index))?;
		let (linear, linear_count) = scan(linear.map(LinearId::index))?;
		let remaining = limits
			.nodes
			.checked_sub(classical_count)
			.and_then(|n| n.checked_sub(linear_count))
			.ok_or_else(|| SemanticError::budget("SSA edit value budget"))?;
		Ok(Self {
			owner,
			next,
			linear,
			remaining,
			limit: limits.nodes,
		})
	}

	pub(super) fn transaction(&self, owner: ProgramId) -> Result<Self, SemanticError> {
		if self.owner != owner {
			return Err(SemanticError::invalid("foreign SSA edit allocator"));
		}
		Ok(Self { ..*self })
	}

	fn advance(&mut self, linear: bool) -> Result<usize, SemanticError> {
		let remaining = self.remaining.checked_sub(1).ok_or_else(|| {
			SemanticError::limit(
				crate::diagnostic::ResourceKind::CompileNodes,
				self.limit.saturating_add(1),
				self.limit,
				"SSA edit value budget exhausted",
			)
		})?;
		let next = if linear {
			&mut self.linear
		} else {
			&mut self.next
		};
		let index = *next;
		*next = index
			.checked_add(1)
			.ok_or_else(|| SemanticError::budget("SSA edit identity overflow"))?;
		self.remaining = remaining;
		Ok(index)
	}

	/// Allocate a fresh classical identity without publishing a definition.
	/// # Errors
	/// Rejects identity overflow and exhaustion of the shared value budget.
	pub fn allocate(&mut self, ty: Type) -> Result<Value, SemanticError> {
		let id = ValueId::new(self.owner, self.advance(false)?);
		Ok(Value { id, ty })
	}

	/// Allocate a fresh linear identity without publishing a definition.
	/// # Errors
	/// Rejects identity overflow and exhaustion of the shared value budget.
	pub fn allocate_linear(&mut self, ty: LinearType) -> Result<LinearValue, SemanticError> {
		let id = LinearId::new(self.owner, self.advance(true)?);
		Ok(LinearValue { id, ty })
	}
}
impl Program {
	/// Start one edit transaction. Classical and linear definitions, including
	/// order tokens, consume the same allowance. Reverify after editing.
	/// # Errors
	/// Rejects invalid input, resource exhaustion and identity overflow.
	pub fn value_allocator(&self, limits: CompileLimits) -> Result<ValueAllocator, SemanticError> {
		verify::verify(self, limits)?;
		let classical = self.blocks.iter().flat_map(|block| {
			block
				.arguments
				.iter()
				.chain(block.instructions.iter().flat_map(|item| &item.results))
		});
		let linear = self.blocks.iter().flat_map(|block| {
			block.linear_arguments.iter().map(|v| v.id).chain(
				block
					.instructions
					.iter()
					.flat_map(super::Instruction::linear_definitions),
			)
		});
		ValueAllocator::new(self.id, classical.map(|v| v.id), linear, limits)
	}

	/// Append a coherent oracle with a whole input and exit tuple.
	/// Reverify the candidate and bind its separately admitted body before use.
	/// # Errors
	/// Rejects foreign allocators, empty interfaces, collisions and resource exhaustion.
	pub fn append_oracle_region(
		&mut self,
		capture: usize,
		width: usize,
		values: &mut ValueAllocator,
		limits: CompileLimits,
	) -> Result<RegionId, SemanticError> {
		self.append_oracle(capture, width, false, values, limits)
	}

	/// Append a fused oracle for verification by [`Self::verify_target`] only.
	/// # Errors
	/// Rejects foreign allocators, empty interfaces, collisions and resource exhaustion.
	pub fn append_target_oracle_region(
		&mut self,
		capture: usize,
		width: usize,
		values: &mut ValueAllocator,
		limits: CompileLimits,
	) -> Result<RegionId, SemanticError> {
		self.append_oracle(capture, width, true, values, limits)
	}

	fn admit_oracle(
		&self,
		capture: usize,
		width: usize,
		limits: CompileLimits,
	) -> Result<(), SemanticError> {
		if width == 0
			|| self.regions.iter().any(|region| {
				region
					.oracle
					.as_ref()
					.is_some_and(|id| id.index() == capture)
			}) {
			return Err(SemanticError::invalid(
				"empty or duplicate synthetic oracle",
			));
		}
		let qubits = self.slots.iter().try_fold(width, |n, slot| match slot.ty {
			Type::Qubit(count) => sum([n, count]),
			_ => Ok(n),
		})?;
		let mut nodes = sum([self.regions.len(), width, 3])?;
		for block in &self.blocks {
			nodes = sum([
				nodes,
				block.arguments.len(),
				block.linear_arguments.len(),
				block.instructions.len(),
			])?;
			for item in &block.instructions {
				nodes = sum([
					nodes,
					item.results.len(),
					item.linear_results.len(),
					usize::from(item.order.is_some()),
				])?;
			}
		}
		// Include temporary growth of the outer vectors, the block, names,
		// parameter slots and both complete linear tuples.
		let extra = width
			.checked_mul(512)
			.ok_or_else(|| SemanticError::budget("synthetic oracle storage overflow"))?;
		let heap = self.heap()?;
		if qubits > limits.qubits
			|| sum([self.slots.len(), width])? > limits.slots
			|| sum([self.blocks.len(), 1])? > limits.blocks
			|| nodes > limits.nodes
			|| sum([heap, heap, extra, 4096])? > limits.storage_bytes
		{
			return Err(SemanticError::budget("synthetic oracle resources"));
		}
		Ok(())
	}

	fn append_oracle(
		&mut self,
		capture: usize,
		width: usize,
		terminal_fused: bool,
		values: &mut ValueAllocator,
		limits: CompileLimits,
	) -> Result<RegionId, SemanticError> {
		let mut pending = values.transaction(self.id)?;
		self.admit_oracle(capture, width, limits)?;
		let region = RegionId::new(self.id, self.regions.len());
		let block = BlockId::new(self.id, self.blocks.len());
		let mut name = format!("__oracle_region_{}", region.index());
		while self.regions.iter().any(|item| item.name == name) {
			if name.len() >= 1024 {
				return Err(SemanticError::budget("synthetic oracle name"));
			}
			name.push('_');
		}
		let memory = pending.allocate(Type::Memory)?;
		let mut linear_arguments = Vec::new();
		let allocation = |_| SemanticError::budget("synthetic oracle allocation");
		linear_arguments
			.try_reserve_exact(sum([width, 1])?)
			.map_err(allocation)?;
		for _ in 0..width {
			linear_arguments.push(pending.allocate_linear(LinearType::Qubit)?);
		}
		linear_arguments.push(pending.allocate_linear(LinearType::Order)?);
		let linear_outputs = linear_arguments.iter().map(|value| value.id).collect();
		let mut parameters = Vec::new();
		parameters.try_reserve_exact(width).map_err(allocation)?;
		self.slots.try_reserve_exact(width).map_err(allocation)?;
		self.blocks.try_reserve_exact(1).map_err(allocation)?;
		self.regions.try_reserve_exact(1).map_err(allocation)?;
		for index in 0..width {
			let id = SlotId::new(self.id, self.slots.len());
			self.slots.push(Slot {
				id,
				region,
				name: format!("q{index}"),
				ty: Type::Qubit(1),
				mutable: true,
				interface: Interface::Parameter,
				reference: true,
			});
			parameters.push(id);
		}
		self.regions.push(Region {
			id: region,
			name,
			entry: block,
			parameters,
			result: Type::Void,
			gate: true,
			oracle: Some(OracleId::new(capture)),
			terminal_fused,
		});
		self.blocks.push(Block {
			id: block,
			region,
			terminator: Some(Terminator::Return {
				value: None,
				memory: memory.id,
			}),
			arguments: vec![memory],
			linear_arguments,
			instructions: vec![],
			linear_outputs,
			predecessors: vec![],
			sealed: true,
		});
		*values = pending;
		Ok(region)
	}
}
