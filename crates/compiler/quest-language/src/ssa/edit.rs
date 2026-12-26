//! Fresh program-owned identities for one unverified transformation transaction.
use super::{
	Block, BlockId, Interface, OracleId, Program, ProgramId, Region, RegionId, Slot, SlotId,
	Terminator, Type, Value, ValueId,
	linear::{LinearId, LinearType, LinearValue},
};
use crate::semantic::{CompileLimits, SemanticError};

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
	/// Append an empty coherent oracle interface to an unverified transaction.
	/// The caller supplies the separately admitted payload and must reverify the
	/// entire candidate before execution. Zero-wire oracle interfaces are invalid.
	/// # Errors
	/// Rejects foreign allocators, capture collisions and resource exhaustion.
	pub fn append_oracle_region(
		&mut self,
		capture: usize,
		width: usize,
		values: &mut ValueAllocator,
		limits: CompileLimits,
	) -> Result<RegionId, SemanticError> {
		self.append_oracle_region_with_kind(capture, width, false, values, limits)
	}

	/// Append a target-fused synthetic oracle interface to an unverified target
	/// transaction. Portable verification and artifact loading reject `terminal_fused`.
	/// # Errors
	/// Rejects foreign allocators, capture collisions and resource exhaustion.
	pub fn append_target_oracle_region(
		&mut self,
		capture: usize,
		width: usize,
		values: &mut ValueAllocator,
		limits: CompileLimits,
	) -> Result<RegionId, SemanticError> {
		self.append_oracle_region_with_kind(capture, width, true, values, limits)
	}

	fn append_oracle_region_with_kind(
		&mut self,
		capture: usize,
		width: usize,
		terminal_fused: bool,
		values: &mut ValueAllocator,
		limits: CompileLimits,
	) -> Result<RegionId, SemanticError> {
		use crate::semantic::retained::Heap as _;
		if width == 0 || width > limits.qubits || values.owner != self.id {
			return Err(SemanticError::invalid("invalid synthetic oracle interface"));
		}
		if self.regions.iter().any(|region| {
			region
				.oracle
				.as_ref()
				.is_some_and(|id| id.index() == capture)
		}) {
			return Err(SemanticError::invalid("synthetic oracle capture collision"));
		}
		let slots = self
			.slots
			.len()
			.checked_add(width)
			.ok_or_else(|| SemanticError::budget("synthetic oracle slots"))?;
		let blocks = self
			.blocks
			.len()
			.checked_add(1)
			.ok_or_else(|| SemanticError::budget("synthetic oracle blocks"))?;
		let nodes = super::verify::node_count(self)?
			.checked_add(2)
			.ok_or_else(|| SemanticError::budget("synthetic oracle nodes"))?;
		let extra = width
			.checked_mul(512)
			.and_then(|n| n.checked_add(1024))
			.ok_or_else(|| SemanticError::budget("synthetic oracle bytes"))?;
		let bytes = self
			.heap()?
			.checked_add(extra)
			.ok_or_else(|| SemanticError::budget("synthetic oracle bytes"))?;
		if slots > limits.slots
			|| blocks > limits.blocks
			|| nodes > limits.nodes
			|| bytes > limits.storage_bytes
		{
			return Err(SemanticError::budget("synthetic oracle resources"));
		}
		let region = RegionId::new(self.id, self.regions.len());
		let block = BlockId::new(self.id, self.blocks.len());
		let mut name = format!("__oracle_region_{}", region.index());
		while self.regions.iter().any(|item| item.name == name) {
			name.push('_');
			if name.len() > limits.storage_bytes.min(1024) {
				return Err(SemanticError::budget("synthetic oracle name"));
			}
		}
		self.slots
			.try_reserve_exact(width)
			.map_err(|_| SemanticError::budget("synthetic oracle allocation"))?;
		self.blocks
			.try_reserve_exact(1)
			.map_err(|_| SemanticError::budget("synthetic oracle allocation"))?;
		self.regions
			.try_reserve_exact(1)
			.map_err(|_| SemanticError::budget("synthetic oracle allocation"))?;
		let memory = values.allocate(Type::Memory)?;
		let mut parameters = Vec::new();
		parameters
			.try_reserve_exact(width)
			.map_err(|_| SemanticError::budget("synthetic oracle allocation"))?;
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
			arguments: vec![memory.clone()],
			instructions: vec![],
			terminator: Some(Terminator::Return {
				value: None,
				memory: memory.id,
			}),
			predecessors: vec![],
			sealed: true,
		});
		Ok(region)
	}
	/// Start a bounded identity allocation transaction from a verified candidate.
	/// The candidate stays unverified after edits; IDs carry no dominance/type proof.
	/// # Errors
	/// Rejects malformed source IR, budgets and identity overflow.
	pub fn value_allocator(&self, limits: CompileLimits) -> Result<ValueAllocator, SemanticError> {
		self.validate(limits)?;
		let classical = self.blocks.iter().flat_map(|block| {
			block
				.arguments
				.iter()
				.chain(block.instructions.iter().flat_map(|item| &item.results))
		});
		ValueAllocator::new(self.id, classical.map(|v| v.id), std::iter::empty(), limits)
	}
}
