//! Structural ordering for the Clifford+T objective.
use crate::{
	BoundGate, BudgetCategory, BudgetLedger, Error, Instruction, OccurrenceId, Operation,
	RegionPlan, Result,
};

/// Clifford+T V2 orders plans lexicographically by the fields below.
///
/// Counts describe explicit instructions in the plan. A mixed circuit is
/// neither decomposed into Clifford+T gates nor rejected for containing other
/// instructions. An oracle call contributes one instruction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct CliffordCost {
	t_count: u64,
	t_depth: u64,
	multi_qubit_count: u64,
	dependency_depth: u64,
	total_operations: u64,
}

const fn is_t(instruction: &Instruction) -> bool {
	matches!(
		instruction.operation(),
		Operation::Gate {
			gate: BoundGate::T | BoundGate::Tdg,
			..
		}
	)
}

fn count(value: usize) -> Result<u64> {
	u64::try_from(value).map_err(|_| Error::Budget("Clifford cost"))
}

impl CliffordCost {
	pub(super) fn from_plan(plan: &RegionPlan, ledger: &BudgetLedger) -> Result<Self> {
		let instructions = plan.instructions();
		let nodes = instructions.len();
		let edges = plan.dependencies().len();
		// Charge the ordered-map lookups and instruction scans. The depth walk
		// holds two trees (including their root nodes) and growing predecessor
		// vectors. Reserve their scratch before entering the walk.
		let work = nodes
			.checked_add(edges)
			.and_then(|n| n.checked_mul(64))
			.ok_or(Error::Budget("Clifford cost work"))?;
		let storage = nodes
			.checked_mul(512)
			.and_then(|n| n.checked_add(if nodes == 0 { 0 } else { 1024 }))
			.and_then(|n| {
				n.checked_add(edges.checked_mul(const { 4 * size_of::<OccurrenceId>() })?)
			})
			.ok_or(Error::Budget("Clifford cost storage"))?;
		let _scratch =
			ledger.reserve(BudgetCategory::Verification, count(work)?, count(storage)?)?;
		let (dependency_depth, t_depth) = plan.dependency_depths_by(is_t);
		let t_count = instructions.iter().filter(|gate| is_t(gate)).count();
		let multi_qubit_count = instructions
			.iter()
			.filter(|instruction| {
				matches!(
					instruction.operation(),
					Operation::Gate { targets, controls, .. }
						if targets.len().saturating_add(controls.len()) >= 2
				)
			})
			.count();
		Ok(Self {
			t_count: count(t_count)?,
			t_depth: count(t_depth)?,
			multi_qubit_count: count(multi_qubit_count)?,
			dependency_depth: count(dependency_depth)?,
			total_operations: count(nodes)?,
		})
	}

	/// Number of explicit T and T† gates, including controlled gates.
	#[must_use]
	pub const fn t_count(self) -> u64 {
		self.t_count
	}
	/// Maximum number of explicit T and T† gates along any dependency path.
	#[must_use]
	pub const fn t_depth(self) -> u64 {
		self.t_depth
	}
	/// Number of gates on two or more wires, including controls.
	#[must_use]
	pub const fn multi_qubit_count(self) -> u64 {
		self.multi_qubit_count
	}
	/// Longest dependency path, counting every instruction.
	#[must_use]
	pub const fn dependency_depth(self) -> u64 {
		self.dependency_depth
	}
	/// Number of instructions, including barriers and effects.
	#[must_use]
	pub const fn total_operations(self) -> u64 {
		self.total_operations
	}
}
