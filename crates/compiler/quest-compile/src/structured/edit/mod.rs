//! Block-local interfaces for rewrites on verified linear SSA.
mod rewire;
mod routines;
#[cfg(test)]
mod tests;
mod view;

use super::exact::{self, Wire};
use crate::{LanguageError, StructuredQuantumError};
use quest_language::ssa::{BlockId, RegionId, SnapshotId};
use quest_language::{
	GateKind, SourceSpan,
	classical::ScalarValue,
	semantic::CompileLimits,
	ssa::{
		self, Block, BlockHandle, Instruction, InstructionKind as K, LinearId, SlotId, ValueId,
		VerifiedProgram,
	},
};
use std::collections::BTreeMap;
pub use view::{Item, View};

type Result<T> = std::result::Result<T, StructuredQuantumError>;

#[derive(Clone, Debug)]
pub struct ResolvedGate {
	/// Current instruction in the input to this edit. Several instructions
	/// emitted by an earlier edit may have exactly the same source span.
	pub origin: usize,
	/// The source kind and direction survive canonical matching. A newly
	/// synthesized gate uses its own kind and explicit controls.
	pub original: Option<(GateKind, bool)>,
	pub gate: GateKind,
	pub arguments: Vec<ValueId>,
	pub parameters: Vec<u64>,
	pub wires: Vec<Wire>,
	pub controls: Vec<bool>,
	pub inverse: bool,
	pub span: Option<SourceSpan>,
}

// Both publications have the same linear CFG. The routine table may
// additionally supply coherent instructions at a scalar binding block.
pub trait Graph: Sized {
	type Id: Eq + Copy;
	type Modifiers: view::Modifiers;
	fn blocks(&self) -> &[Block<Self::Id, Self::Modifiers>];
	fn handle(&self, id: BlockId) -> Option<BlockHandle>;
	fn snapshot(&self) -> SnapshotId;
	fn table_bytes(&self) -> Result<usize>;
	// Routine editing owns its input, including the shared capture bank.
	// The older callers supply a scratch allowance separately.
	fn input_bytes(&self) -> usize {
		0
	}
	fn routines(&self) -> &[ssa::Routine] {
		&[]
	}
	fn view<'a>(editor: &mut Editor<'a, Self>, handle: BlockHandle) -> Result<View<'a, Self::Id>>;
	fn publish(editor: Editor<'_, Self>, windows: Vec<Window>) -> Result<Edited<Self>>;
}

pub struct Editor<'a, P = VerifiedProgram> {
	source: &'a P,
	constants: BTreeMap<ValueId, u64>,
	budget: Budget,
}

struct Budget {
	work: exact::Budget,
	limits: CompileLimits,
}

impl Budget {
	fn charge(&mut self, count: usize, bytes_per_item: usize) -> Result<()> {
		self.work.charge(count)?;
		self.limits.storage_bytes = count
			.checked_mul(bytes_per_item)
			.and_then(|n| self.limits.storage_bytes.checked_sub(n))
			.ok_or(crate::Error::StorageLimit)?;
		Ok(())
	}
}

impl<'a> Editor<'a> {
	pub fn new(
		source: &'a VerifiedProgram,
		captures: &[ScalarValue],
		limits: CompileLimits,
		work: usize,
	) -> Result<Self> {
		Self::scan(source, captures, limits, work)
	}
}

impl<'a, P: Graph> Editor<'a, P> {
	/// Supply no captures for literal-only passes.
	fn scan(
		source: &'a P,
		captures: &[ScalarValue],
		limits: CompileLimits,
		work: usize,
	) -> Result<Self> {
		let mut budget = Budget {
			limits,
			work: exact::Budget {
				used: 0,
				limit: work,
			},
		};
		budget.limits.storage_bytes = limits
			.storage_bytes
			.checked_sub(source.input_bytes())
			.ok_or(crate::Error::StorageLimit)?;
		let mut constants = BTreeMap::new();
		let radians = |value: ScalarValue| {
			value
				.to_f64()
				.ok()
				.filter(|a| a.is_finite())
				.map(f64::to_bits)
		};
		for block in source.blocks() {
			budget.charge(block.instructions.len(), 0)?;
			for op in &block.instructions {
				let [result] = op.results.as_slice() else {
					continue;
				};
				let value = match op.kind {
					K::Constant(value) => radians(value),
					K::Capture { index, .. } => captures.get(index).copied().and_then(radians),
					// Keep the converted ID. Caller evaluation and its failure
					// order stay in the binding block even on deletion.
					K::GateParameter { value } => constants.get(&value).copied(),
					_ => None,
				};
				if let Some(value) = value {
					budget.charge(1, 192)?;
					constants.insert(result.id, value);
				}
			}
		}
		Ok(Self {
			source,
			constants,
			budget,
		})
	}

	pub fn literals(source: &'a P, limits: CompileLimits, work: usize) -> Result<Self> {
		Self::scan(source, &[], limits, work)
	}

	pub fn block(&mut self, handle: BlockHandle) -> Result<View<'a, P::Id>> {
		P::view(self, handle)
	}

	fn cfg(
		&mut self,
		block: &'a Block<P::Id, P::Modifiers>,
		slots: &'a [ssa::Slot<P::Id>],
		parameters: &[SlotId],
		entry: Option<BlockId>,
	) -> Result<View<'a, P::Id>> {
		self.budget.charge(block.linear_arguments.len(), 384)?;
		self.budget.charge(block.instructions.len(), 320)?;
		let mut view = View::new(slots);
		view.items.reserve_exact(block.instructions.len());
		if entry.is_none() {
			self.budget.charge(parameters.len(), 0)?;
			let ids = parameters.iter().copied().filter(|id| {
				slots
					.get(id.index())
					.is_some_and(|slot| matches!(slot.ty, ssa::Type::Qubit(_)))
			});
			view.inputs(block, ids);
		} else if entry != Some(block.id) {
			self.budget.charge(slots.len(), 0)?;
			let ids = slots
				.iter()
				.filter(|s| s.region == block.region && matches!(s.ty, ssa::Type::Qubit(_)))
				.map(|s| s.id);
			view.inputs(block, ids);
		}
		for (index, op) in block.instructions.iter().enumerate() {
			self.budget.charge(op.linear_results.len(), 384)?;
			if let K::Gate {
				arguments,
				modifiers,
				..
			} = &op.kind
			{
				self.budget.charge(arguments.len(), 64)?;
				self.budget.work.charge(view::Modifiers::cost(modifiers))?;
			}
			view.record(index, op, &self.constants)?;
		}
		Ok(view)
	}
}

/// Select static gates in increasing original instruction order. The
/// last selected position anchors all emissions, so parameters dominate.
pub struct Window {
	pub block: BlockHandle,
	pub positions: Vec<usize>,
	pub replacement: Replacement,
	/// All selected wires in report order, or None for each gate's operand order.
	pub interface: Option<Vec<Wire>>,
}

pub enum Replacement {
	Gates(Vec<ResolvedGate>),
	/// A target-only oracle with an explicitly ordered interface.
	Oracle(usize),
}

#[derive(Debug, Clone)]
pub struct StructuredOccurrence {
	pub block: ssa::BlockId,
	pub instruction: usize,
	pub span: Option<SourceSpan>,
}

#[derive(Debug, Clone)]
pub struct StructuredQuantumRewrite {
	pub inputs: Vec<StructuredOccurrence>,
	pub outputs: Vec<LinearId>,
}

#[derive(Debug)]
pub struct Edited<P = VerifiedProgram> {
	pub program: P,
	pub rewrites: Vec<StructuredQuantumRewrite>,
	pub work: usize,
}

impl<P: Graph> Editor<'_, P> {
	/// Scratch still available while the current planning view is live.
	pub const fn remaining_storage(&self) -> usize {
		self.budget.limits.storage_bytes
	}

	/// Charge the caller's selection and proof work to the same request.
	pub const fn work(&mut self) -> &mut exact::Budget {
		&mut self.budget.work
	}

	/// Apply nonoverlapping selections in program order. Nothing is
	/// published until the complete candidate passes verification.
	pub fn apply(self, windows: Vec<Window>) -> Result<Edited<P>> {
		P::publish(self, windows)
	}

	fn write(
		&mut self,
		windows: Vec<Window>,
		blocks: &mut [Block<P::Id, P::Modifiers>],
		values: &mut ssa::ValueAllocator,
		oracles: &BTreeMap<usize, P::Id>,
	) -> Result<Vec<StructuredQuantumRewrite>> {
		self.budget.charge(windows.len(), 128)?;
		let mut rewrites = Vec::with_capacity(windows.len());
		let mut windows = windows.into_iter().peekable();
		let mut previous = None;
		while let Some(window) = windows.peek() {
			let handle = window.block;
			if previous.is_some_and(|id| id >= handle.id()) {
				return Err(crate::Error::InvalidId.into());
			}
			previous = Some(handle.id());
			let view = self.block(handle)?;
			let block = blocks
				.get_mut(handle.id().index())
				.ok_or(crate::Error::InvalidId)?;
			let mut writer = rewire::Writer::new(view, block, &mut self.budget, values)?;
			while let Some(plan) = windows.next_if(|win| win.block == handle) {
				rewrites.push(writer.replace(plan, oracles)?);
			}
			writer.finish(block)?;
		}
		Ok(rewrites)
	}
}

impl Graph for VerifiedProgram {
	type Id = RegionId;
	type Modifiers = Vec<ssa::GateModifier>;
	fn blocks(&self) -> &[Block] {
		self.blocks()
	}
	fn handle(&self, id: BlockId) -> Option<BlockHandle> {
		self.block_handle(id)
	}
	fn snapshot(&self) -> SnapshotId {
		self.snapshot()
	}
	fn table_bytes(&self) -> Result<usize> {
		Ok(self.retained_bytes().map_err(LanguageError::from)?)
	}
	fn view<'a>(editor: &mut Editor<'a, Self>, handle: BlockHandle) -> Result<View<'a>> {
		let source = editor.source;
		let block = source.block(handle).ok_or(crate::Error::InvalidId)?;
		let row = source
			.regions()
			.get(block.region.index())
			.ok_or(crate::Error::InvalidId)?;
		editor.cfg(
			block,
			source.slots(),
			&row.parameters,
			(row.id == source.program().entry).then_some(row.entry),
		)
	}
	fn publish(mut editor: Editor<'_, Self>, windows: Vec<Window>) -> Result<Edited> {
		let size = editor
			.source
			.retained_bytes()
			.map_err(LanguageError::from)?;
		// Charge the clone and validation scans in machine words, including
		// nested operands and classical data. Verifier tables must fit in
		// the remaining byte allowance after editor allocations.
		let words = size.div_ceil(size_of::<usize>());
		editor.budget.work.charge(words)?;
		let mut values = editor
			.source
			.program()
			.value_allocator(editor.budget.limits)
			.map_err(LanguageError::from)?;
		editor.budget.work.charge(words)?;
		editor.budget.charge(1, size)?;
		if windows.is_empty() {
			return Ok(Edited {
				program: editor.source.clone(),
				rewrites: vec![],
				work: editor.budget.work.used,
			});
		}
		let mut candidate = editor.source.program().clone();
		let mut oracles = BTreeMap::new();
		for plan in &windows {
			if let Replacement::Oracle(capture) = plan.replacement {
				let width = plan
					.interface
					.as_ref()
					.ok_or(crate::Error::InvalidId)?
					.len();
				editor.budget.charge(1, 4096)?;
				editor.budget.charge(width, 512)?;
				editor.budget.work.charge(words)?;
				let region = candidate
					.append_target_oracle_region(capture, width, &mut values, editor.budget.limits)
					.map_err(LanguageError::from)?;
				oracles.insert(capture, region);
			}
		}
		let rewrites = editor.write(windows, &mut candidate.blocks, &mut values, &oracles)?;
		editor.budget.work.charge(words)?;
		let program = if oracles.is_empty() {
			candidate.verify(editor.budget.limits)
		} else {
			candidate.verify_target(editor.budget.limits)
		}
		.map_err(LanguageError::from)?;
		Ok(Edited {
			program,
			rewrites,
			work: editor.budget.work.used,
		})
	}
}
