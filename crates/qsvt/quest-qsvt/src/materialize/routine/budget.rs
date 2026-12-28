//! Admit the active stack and each binding before allocating their storage.
//! One visit per written binding path, independent of fixed repetition.
use super::{Frame, RoutineDefinition, scalar::Cell};
use crate::{Error, NumericalPolicy, Result};
use quest_compile::language::ssa::{CoherentOperation, LinearId, RoutineAngle, ValueId};

pub(super) struct Budget {
	remaining: usize,
	visits: usize,
	exact: usize,
}

fn bytes<T>(count: usize) -> Result<usize> {
	count
		.checked_mul(size_of::<T>())
		.ok_or(Error::Budget("dense reference storage"))
}

impl Budget {
	pub fn new(depth: usize, dimension: usize, policy: NumericalPolicy) -> Result<Self> {
		// A suspended frame retains its partial product and at most one
		// completed child. The active one holds its output, both children,
		// a product, an adjoint and a snapshot. The final embedding in an
		// existing program also needs that program's matrix.
		let copies = depth
			.checked_mul(2)
			.and_then(|n| n.checked_add(5))
			.ok_or(Error::Budget("dense frame count"))?;
		let size = policy.check(dimension, dimension, copies)?;
		let mut budget = Self {
			remaining: policy.max_bytes,
			visits: policy
				.max_bytes
				.checked_div(size_of::<quest_compile::Operation>())
				.ok_or(Error::Budget("dense binding work"))?,
			exact: 0,
		};
		budget.reserve(
			size.checked_mul(copies)
				.ok_or(Error::Budget("dense matrix stack"))?,
		)?;
		budget.reserve(bytes::<Frame<'_>>(depth)?)?;
		Ok(budget)
	}

	fn reserve(&mut self, amount: usize) -> Result<()> {
		self.remaining = self
			.remaining
			.checked_sub(amount)
			.ok_or(Error::Budget("dense scratch"))?;
		Ok(())
	}

	fn visit(&mut self, count: usize) -> Result<()> {
		self.visits = self
			.visits
			.checked_sub(count)
			.ok_or(Error::Budget("dense binding work"))?;
		Ok(())
	}

	// One exact expression at a time. Include the symbol map, four copies
	// of the source, dyadic substitutions, and the 4096-bit pi enclosure
	// scratch used by the exact scalar contract.
	fn expression(&mut self, angle: &RoutineAngle) -> Result<()> {
		let RoutineAngle::Expression(expr) = angle else {
			return Ok(());
		};
		if !expr.is_exact() {
			return Ok(());
		}
		let nodes = usize::try_from(expr.equivalence_work_estimate()?)
			.map_err(|_| Error::Budget("angle work"))?;
		self.visit(nodes)?;
		let scratch = bytes::<[u8; 4096]>(nodes)?
			.checked_add(256 * 1024)
			.ok_or(Error::Budget("angle storage"))?;
		if scratch > self.remaining {
			return Err(Error::Budget("angle scratch"));
		}
		let peak = bytes::<[u8; 4]>(expr.retained_bytes()?)?
			.checked_add(scratch)
			.ok_or(Error::Budget("angle arithmetic"))?;
		self.exact = self.exact.max(peak);
		Ok(())
	}

	pub fn enter(&mut self, def: RoutineDefinition<'_>, angles: usize) -> Result<usize> {
		let prior = self.remaining;
		let body = def.body();
		for count in [
			1,
			body.instructions.len(),
			body.phase.len(),
			def.bindings().len(),
			angles,
		] {
			self.visit(count)?;
		}
		self.reserve(bytes::<LinearId>(
			body.linear_arguments.len().saturating_sub(1),
		)?)?;
		self.reserve(bytes::<(usize, f64)>(angles)?)?;
		for item in def.bindings() {
			self.reserve(bytes::<(ValueId, Option<Cell<'_>>)>(item.results.len())?)?;
		}
		for block in def.checkpoints().unwrap_or_default() {
			self.visit(block.steps.len())?;
		}
		for term in &body.phase {
			self.expression(&term.angle)?;
		}
		for item in &body.instructions {
			if let CoherentOperation::Gate { angles, .. } = &item.operation {
				for angle in angles {
					self.expression(angle)?;
				}
			}
			for binding in item.operation.bindings() {
				for angle in &binding.angles {
					self.expression(angle)?;
				}
			}
		}
		if self.exact > self.remaining {
			return Err(Error::Budget("dense exact angle scratch"));
		}
		Ok(prior)
	}

	pub const fn leave(&mut self, previous: usize) {
		self.remaining = previous;
	}
}
