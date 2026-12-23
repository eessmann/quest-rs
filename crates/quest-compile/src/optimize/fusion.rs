//! Operand admission and ordered composition shared by the two numerical passes.
mod order;
pub(super) use order::Products;

use crate::{
	Control, ControlState, Error, Instruction, MatrixPolicy, NumericalOperator, Operation, QubitId,
	Result,
};

pub fn matrix_bytes(operation: &Operation) -> Result<usize> {
	match operation {
		Operation::Numerical { matrix, .. } => Ok(matrix.bytes()),
		Operation::Channel { kraus, .. } => kraus.iter().try_fold(0usize, |sum, k| {
			sum.checked_add(k.bytes())
				.ok_or(Error::Budget("program matrices"))
		}),
		Operation::Conditional { operation, .. } => matrix_bytes(operation),
		_ => Ok(0),
	}
}

pub struct FusionStorage {
	pub result: usize,
	pub peak: usize,
}

impl FusionStorage {
	pub fn retain(&self, resident: usize, released: usize) -> Result<usize> {
		resident
			.checked_sub(released)
			.and_then(|bytes| bytes.checked_add(self.result))
			.ok_or(Error::Budget("fusion retained matrices"))
	}
}

/// A pair whose complete wire interface fits the pass limit. The dense product
/// can be smaller because identical signed controls stay outside both factors.
pub struct FusionPair<'a> {
	earlier: &'a Instruction,
	later: &'a Instruction,
	targets: Vec<QubitId>,
	controls: &'a [Control],
	dimension: usize,
}

impl<'a> FusionPair<'a> {
	pub fn new(
		earlier: &'a Instruction,
		later: &'a Instruction,
		max_qubits: usize,
	) -> Option<Self> {
		let controls = |op: &'a Operation| match op {
			Operation::Gate { controls, .. } | Operation::Numerical { controls, .. } => {
				Some(controls.as_ref())
			}
			_ => None,
		};
		let first = controls(earlier.operation())?;
		let retained = if first == controls(later.operation())? {
			first
		} else {
			&[]
		};
		let limit = max_qubits.checked_sub(retained.len())?;
		let mut targets = Vec::new();
		for operation in [earlier.operation(), later.operation()] {
			let operands = operation.operands();
			let embedded = if retained.is_empty() {
				operands.controls()
			} else {
				&[]
			};
			for wire in operands
				.targets()
				.iter()
				.copied()
				.chain(embedded.iter().map(|c| c.qubit()))
			{
				if !targets.contains(&wire) {
					if targets.len() >= limit {
						return None;
					}
					targets.try_reserve(1).ok()?;
					targets.push(wire);
				}
			}
		}
		let dimension = 1usize.checked_shl(u32::try_from(targets.len()).ok()?)?;
		Some(Self {
			earlier,
			later,
			targets,
			controls: retained,
			dimension,
		})
	}

	pub const fn dimension(&self) -> usize {
		self.dimension
	}

	fn matches_interface(&self, operation: &Operation) -> bool {
		let operands = operation.operands();
		operands.targets() == self.targets && operands.controls() == self.controls
	}

	/// Count live buffers in addition to the already resident input matrices.
	fn temporary_matrices(&self) -> usize {
		if self.matches_interface(self.earlier.operation())
			&& self.matches_interface(self.later.operation())
		{
			// One result plus one realization per symbolic gate.
			match (self.earlier.operation(), self.later.operation()) {
				(Operation::Gate { .. }, Operation::Gate { .. }) => 3,
				(Operation::Numerical { .. }, Operation::Numerical { .. }) => 1,
				_ => 2,
			}
		} else {
			// Two embeddings, the product and a base-gate realization.
			4
		}
	}

	/// The product kernel requires a three-buffer allowance. Already resident
	/// operands count toward the live peak only once.
	pub fn storage(
		&self,
		policy: MatrixPolicy,
		resident: usize,
		limit: usize,
	) -> Option<FusionStorage> {
		let temporaries = self.temporary_matrices();
		let result = policy.check(self.dimension, temporaries.max(3)).ok()?;
		let peak = resident.checked_add(result.checked_mul(temporaries)?)?;
		(peak <= limit).then_some(FusionStorage { result, peak })
	}

	fn realize(&self, operation: &Operation, policy: MatrixPolicy) -> Result<NumericalOperator> {
		let matrix = match operation {
			Operation::Gate { gate, .. } => gate.matrix(policy)?,
			Operation::Numerical { matrix, .. } => matrix.clone(),
			_ => return Err(Error::NotUnitary),
		};
		if self.matches_interface(operation) {
			return Ok(matrix);
		}
		let position = |wire| {
			self.targets
				.iter()
				.position(|&q| q == wire)
				.ok_or(Error::InvalidId)
		};
		let operands = operation.operands();
		let positions = operands
			.targets()
			.iter()
			.copied()
			.map(position)
			.collect::<Result<Vec<_>>>()?;
		let controls = operands
			.controls()
			.iter()
			.filter(|c| !self.controls.contains(c))
			.map(|c| Ok((position(c.qubit())?, c.state() == ControlState::One)))
			.collect::<Result<Vec<_>>>()?;
		Ok(matrix.embedded(&positions, &controls, self.targets.len(), policy)?)
	}

	pub fn compose(self, policy: MatrixPolicy) -> Result<order::Product> {
		let left = self.realize(self.later.operation(), policy)?;
		let right = self.realize(self.earlier.operation(), policy)?;
		Ok(order::Product::new(
			self.earlier,
			self.later,
			Operation::Numerical {
				matrix: left.product(&right, policy)?,
				targets: self.targets.into(),
				controls: self.controls.into(),
			},
		))
	}
}
