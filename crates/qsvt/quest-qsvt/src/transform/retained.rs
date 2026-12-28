//! Count written bindings per path without expanding the call graph.
use crate::{Error, NumericalPolicy, Result};
use quest_compile::language::{
	routine::inspect::RoutineDefinition,
	ssa::{RoutineId, SnapshotId},
};
use std::collections::BTreeMap;

pub(super) struct RetainedCounts {
	remaining: usize,
	subtotals: BTreeMap<(SnapshotId, RoutineId), usize>,
}

struct Frame<'a> {
	def: RoutineDefinition<'a>,
	instruction: usize,
	ordinal: usize,
	count: usize,
}

impl<'a> Frame<'a> {
	const fn new(def: RoutineDefinition<'a>) -> Self {
		Self {
			def,
			instruction: 0,
			ordinal: 0,
			count: 1,
		}
	}

	fn add(&mut self, calls: usize) -> Result<()> {
		self.count = self
			.count
			.checked_add(calls)
			.ok_or(Error::Budget("retained oracle calls"))?;
		Ok(())
	}

	fn next(&mut self) -> Option<RoutineDefinition<'a>> {
		while self.instruction < self.def.body().instructions.len() {
			if let Some(child) = self.def.child_at(self.instruction, self.ordinal) {
				self.ordinal = self.ordinal.saturating_add(1);
				return Some(child);
			}
			self.instruction = self.instruction.saturating_add(1);
			self.ordinal = 0;
		}
		None
	}
}

impl RetainedCounts {
	pub(super) const fn new(policy: NumericalPolicy) -> Self {
		Self {
			remaining: policy.max_bytes,
			subtotals: BTreeMap::new(),
		}
	}

	// A memoized subtotal is charged once to each incoming binding, even
	// when two arms share their definition or execution would be skipped.
	pub(super) fn calls(&mut self, root: RoutineDefinition<'_>) -> Result<usize> {
		if let Some(&count) = self.subtotals.get(&root.identity()) {
			return Ok(count);
		}
		let depth = root.call_frames();
		let scratch = depth
			.checked_mul(size_of::<Frame<'_>>())
			.ok_or(Error::Budget("query stack"))?;
		if scratch > self.remaining {
			return Err(Error::Budget("query stack"));
		}
		let mut stack = Vec::new();
		stack
			.try_reserve_exact(depth)
			.map_err(|_| Error::Budget("query stack"))?;
		stack.push(Frame::new(root));
		loop {
			let frame = stack.last_mut().ok_or(Error::Encoding("query stack"))?;
			if let Some(child) = frame.next() {
				if let Some(&calls) = self.subtotals.get(&child.identity()) {
					frame.add(calls)?;
				} else {
					stack.push(Frame::new(child));
				}
				continue;
			}
			let done = stack.pop().ok_or(Error::Encoding("query frame"))?;
			// As in RetainedStorage, allow an entire tree node per identity,
			// including spare slots and links.
			self.remaining = self
				.remaining
				.checked_sub(1024)
				.filter(|n| *n >= scratch)
				.ok_or(Error::Budget("query index"))?;
			self.subtotals.insert(done.def.identity(), done.count);
			let Some(parent) = stack.last_mut() else {
				return Ok(done.count);
			};
			parent.add(done.count)?;
		}
	}
}

#[cfg(test)]
mod tests {
	use crate::NumericalPolicy;
	use googletest::prelude::*;
	use quest_compile::language::semantic::CompileLimits;
	use quest_compile::{Gate, QuantumRegionBuilder, Routine, Unitary, language::routine::inspect};

	#[gtest]
	fn stored_bindings_count_per_parent_path_regardless_of_power() -> Result<()> {
		let mut builder = QuantumRegionBuilder::new(1, 0)?;
		builder.gate(Gate::H, &[builder.qubit(0)?], &[])?;
		let h = Routine::<Unitary>::from_bound(
			&builder.finish()?.bind(&[])?,
			CompileLimits::default(),
		)?;
		let branch = h.conjugated_by(&h, CompileLimits::default())?;
		let pair = branch.select(&branch, CompileLimits::default())?;
		let mut counts = super::RetainedCounts::new(NumericalPolicy::default());
		for repetitions in [0, 1, 1_000_000] {
			expect_eq!(
				counts.calls(inspect::routine(&branch.repeat(repetitions)?))?,
				3
			);
			expect_eq!(
				counts.calls(inspect::routine(&pair.adjoint().repeat(repetitions)?))?,
				7
			);
		}
		Ok(())
	}

	#[gtest]
	fn exponentially_many_paths_have_a_checked_count() -> Result<()> {
		let limits = CompileLimits {
			call_depth: 128,
			..CompileLimits::default()
		};
		let mut builder = QuantumRegionBuilder::new(1, 0)?;
		builder.gate(Gate::X, &[builder.qubit(0)?], &[])?;
		let mut root = Routine::<Unitary>::from_bound(&builder.finish()?.bind(&[])?, limits)?;
		for _ in 1..usize::BITS {
			root = root.conjugated_by(&root, limits)?;
		}
		let mut counts = super::RetainedCounts::new(NumericalPolicy::default());
		expect_eq!(counts.calls(inspect::routine(&root))?, usize::MAX);
		let too_many = root.conjugated_by(&root, limits)?;
		expect_true!(matches!(
			counts.calls(inspect::routine(&too_many)),
			Err(crate::Error::Budget("retained oracle calls"))
		));
		Ok(())
	}
}
