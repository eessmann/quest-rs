//! Block-local interfaces for rewrites on verified linear SSA.
mod rewire;
#[cfg(test)]
mod tests;
mod view;

use super::exact::{self, Wire};
use crate::{LanguageError, StructuredQuantumError};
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
pub use view::View;

type Result<T> = std::result::Result<T, StructuredQuantumError>;

#[derive(Clone, Debug)]
pub struct ResolvedGate {
	pub gate: GateKind,
	pub arguments: Vec<ValueId>,
	pub parameters: Vec<u64>,
	pub wires: Vec<Wire>,
	pub controls: Vec<bool>,
	pub inverse: bool,
	pub span: Option<SourceSpan>,
}

pub struct Editor<'a> {
	source: &'a VerifiedProgram,
	constants: BTreeMap<ValueId, ScalarValue>,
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
	/// Supply no captures for literal-only passes.
	pub fn new(
		source: &'a VerifiedProgram,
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
		let mut constants = BTreeMap::new();
		for block in source.blocks() {
			budget.charge(block.instructions.len(), 0)?;
			for op in &block.instructions {
				let [result] = op.results.as_slice() else {
					continue;
				};
				let value = match op.kind {
					K::Constant(value) => Some(value),
					K::Capture { index, .. } => captures.get(index).copied(),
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

	pub fn block(&mut self, handle: BlockHandle) -> Result<View<'a>> {
		let block = self.source.block(handle).ok_or(crate::Error::InvalidId)?;
		let region = self
			.source
			.regions()
			.get(block.region.index())
			.ok_or(crate::Error::InvalidId)?;
		let slots = self.source.slots();
		self.budget.charge(block.linear_arguments.len(), 384)?;
		let mut view = View::new(slots);
		if region.id != self.source.program().entry {
			self.budget.charge(region.parameters.len(), 0)?;
			let ids = region.parameters.iter().copied().filter(|id| {
				slots
					.get(id.index())
					.is_some_and(|slot| matches!(slot.ty, ssa::Type::Qubit(_)))
			});
			view.inputs(block, ids);
		} else if region.entry != block.id {
			self.budget.charge(slots.len(), 0)?;
			let ids = slots
				.iter()
				.filter(|s| s.region == block.region && matches!(s.ty, ssa::Type::Qubit(_)))
				.map(|s| s.id);
			view.inputs(block, ids);
		}
		for (index, op) in block.instructions.iter().enumerate() {
			self.budget.charge(1, 320)?;
			self.budget.charge(op.linear_results.len(), 384)?;
			if let K::Gate {
				arguments,
				modifiers,
				..
			} = &op.kind
			{
				self.budget.charge(arguments.len(), 64)?;
				self.budget.work.charge(modifiers.len())?;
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
pub struct Edited {
	pub program: VerifiedProgram,
	pub rewrites: Vec<StructuredQuantumRewrite>,
	pub work: usize,
}

impl Editor<'_> {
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
	pub fn apply(mut self, windows: Vec<Window>) -> Result<Edited> {
		let size = self.source.retained_bytes().map_err(LanguageError::from)?;
		// Charge the clone and validation scans in machine words, including
		// nested operands and classical data. Verifier tables must fit in
		// the remaining byte allowance after editor allocations.
		let words = size.div_ceil(size_of::<usize>());
		self.budget.work.charge(words)?;
		let mut values = self
			.source
			.program()
			.value_allocator(self.budget.limits)
			.map_err(LanguageError::from)?;
		self.budget.work.charge(words)?;
		self.budget.charge(1, size)?;
		if windows.is_empty() {
			return Ok(Edited {
				program: self.source.clone(),
				rewrites: vec![],
				work: self.budget.work.used,
			});
		}
		self.budget.charge(windows.len(), 128)?;
		let mut rewrites = Vec::with_capacity(windows.len());
		let mut candidate = self.source.program().clone();
		let mut oracles = BTreeMap::new();
		for plan in &windows {
			if let Replacement::Oracle(capture) = plan.replacement {
				let width = plan
					.interface
					.as_ref()
					.ok_or(crate::Error::InvalidId)?
					.len();
				self.budget.charge(1, 4096)?;
				self.budget.charge(width, 512)?;
				self.budget.work.charge(words)?;
				let region = candidate
					.append_target_oracle_region(capture, width, &mut values, self.budget.limits)
					.map_err(LanguageError::from)?;
				oracles.insert(capture, region);
			}
		}
		let mut windows = windows.into_iter().peekable();
		let mut previous = None;
		while let Some(window) = windows.peek() {
			let handle = window.block;
			if previous.is_some_and(|id| id >= handle.id()) {
				return Err(crate::Error::InvalidId.into());
			}
			previous = Some(handle.id());
			let view = self.block(handle)?;
			let block = candidate
				.blocks
				.get_mut(handle.id().index())
				.ok_or(crate::Error::InvalidId)?;
			let mut writer = rewire::Writer::new(view, block, &mut self.budget, &mut values)?;
			while let Some(plan) = windows.next_if(|win| win.block == handle) {
				rewrites.push(writer.replace(plan, &oracles)?);
			}
			writer.finish(block)?;
		}
		self.budget.work.charge(words)?;
		let program = if oracles.is_empty() {
			candidate.verify(self.budget.limits)
		} else {
			candidate.verify_target(self.budget.limits)
		}
		.map_err(LanguageError::from)?;
		Ok(Edited {
			program,
			rewrites,
			work: self.budget.work.used,
		})
	}
}
