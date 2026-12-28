//! Keep the finite source debits alongside the actual schedule. The native
//! walk requests resources and accounts for scalar arguments in one visit.
use crate::Operation;

#[derive(Debug, Clone, Copy, thiserror::Error)]
#[error("interpreter step limit exceeded")]
pub struct StepLimit;

type Result<T> = std::result::Result<T, StepLimit>;

/// Steps before the first operation, including captures in untaken arms.
#[derive(Clone, Copy, Debug)]
pub struct Debits(usize);

impl Debits {
	pub fn new(qubits: usize, bits: usize) -> Result<Self> {
		// Enter the caller and its first block. Each output bit initializes
		// with a constant, an explicit bit cast and a store.
		bits.checked_mul(3)
			.and_then(|n| n.checked_add(qubits))
			.and_then(|n| n.checked_add(2))
			.map(Self)
			.ok_or(StepLimit)
	}

	/// Include a written instruction once, including nested guards.
	pub fn include(&mut self, operation: &Operation) -> Result<()> {
		let mut count = 0;
		operation.visit_nested(&mut |op| match op {
			Operation::Gate { gate, .. } => count = gate.parameters().count(),
			Operation::GlobalPhase { .. } => count = 1,
			_ => {}
		});
		self.0 = self.0.checked_add(count).ok_or(StepLimit)?;
		Ok(())
	}

	pub const fn start(self, limit: usize) -> Result<Steps> {
		if self.0 > limit {
			return Err(StepLimit);
		}
		Ok(Steps {
			used: self.0,
			limit,
		})
	}
}

pub struct Steps {
	used: usize,
	limit: usize,
}

#[derive(Debug, Clone, Copy)]
pub enum Step {
	/// Source instruction and actual backend operation.
	Primitive,
	/// Successful measurement has already incremented progress.
	Store,
	/// Load, cast, branch and enter the chosen successor.
	Condition,
	/// Jump and enter the join after a taken body.
	Join,
}

impl Steps {
	pub fn charge(&mut self, step: Step) -> Result<()> {
		let cost = match step {
			Step::Store => 1,
			Step::Primitive | Step::Join => 2,
			Step::Condition => 4,
		};
		self.used = self.next(cost)?;
		Ok(())
	}

	fn next(&self, cost: usize) -> Result<usize> {
		self.used
			.checked_add(cost)
			.filter(|&n| n <= self.limit)
			.ok_or(StepLimit)
	}

	/// Pass progress after the call instruction to the common routine
	/// walker. A closed check can also return its proof to the caller.
	pub fn call<T, E: From<StepLimit>>(
		&mut self,
		walk: impl FnOnce(usize) -> std::result::Result<(T, usize), E>,
	) -> std::result::Result<T, E> {
		let start = self.next(1)?;
		let (result, total) = walk(start)?;
		if !(start..=self.limit).contains(&total) {
			return Err(StepLimit.into());
		}
		self.used = total;
		Ok(result)
	}

	/// Charge the final terminator.
	pub fn finish(self) -> Result<usize> {
		self.next(1)
	}
}
