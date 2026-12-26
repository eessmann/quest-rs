//! Structural ordering for the Clifford+T objective.
use crate::{
	BoundGate, BudgetCategory, BudgetLease, BudgetLedger, Error, FusedRegion, Gate, Instruction,
	OccurrenceId, Operation, QuantumRegion, RegionPlan, Result, dependency_depths,
};
use quest_language::quantum::model::SemanticOperation;
use std::collections::BTreeSet;

/// Clifford+T V2 orders plans lexicographically by the fields below.
///
/// Counts describe explicit instructions in the plan. A mixed circuit is
/// neither decomposed into Clifford+T gates nor rejected for containing other
/// instructions. An oracle call contributes one instruction. Both depths follow
/// wire, classical and explicit dependencies, excluding sampling order alone.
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

// Charge every edge, including those retained solely for seeded replay.
// The node allowance covers the ordered indices, schedule and vector headers.
// The edge allowance covers the unbound edge copy plus the growing lists of
// borrowed predecessors. Drop the positions index before building the depth map.
fn reserve_depth(ledger: &BudgetLedger, nodes: usize, edges: usize) -> Result<BudgetLease> {
	let work = nodes
		.checked_add(edges)
		.and_then(|n| n.checked_mul(64))
		.ok_or(Error::Budget("Clifford cost work"))?;
	let storage = nodes
		.checked_mul(512)
		.and_then(|n| n.checked_add(if nodes == 0 { 0 } else { 1024 }))
		.and_then(|n| n.checked_add(edges.checked_mul(const { 4 * size_of::<OccurrenceId>() })?))
		.ok_or(Error::Budget("Clifford cost storage"))?;
	ledger.reserve(BudgetCategory::Verification, count(work)?, count(storage)?)
}

impl CliffordCost {
	pub(crate) const fn from_raw(
		t_count: u64,
		t_depth: u64,
		multi_qubit_count: u64,
		dependency_depth: u64,
		total_operations: u64,
	) -> Self {
		Self {
			t_count,
			t_depth,
			multi_qubit_count,
			dependency_depth,
			total_operations,
		}
	}

	/// Compute deployment-free Clifford+T structural counts directly on an unbound
	/// `QuantumRegion`, enabling pre-bind portable beam search without a `DeploymentSnapshot`.
	/// # Errors
	/// Rejects exhausted budget ledger or arithmetic overflow.
	pub fn from_region(region: &QuantumRegion, ledger: &BudgetLedger) -> Result<Self> {
		let occurrences = region.occurrences();
		let nodes = occurrences.len();
		let _scratch = reserve_depth(ledger, nodes, region.dependency_count())?;
		let is_t_semantic = |op: &SemanticOperation| {
			matches!(
				op,
				SemanticOperation::Gate {
					gate: Gate::T | Gate::Tdg,
					..
				}
			)
		};
		let t_gates: BTreeSet<_> = occurrences
			.iter()
			.filter(|occ| is_t_semantic(&occ.operation))
			.map(|occ| occ.id)
			.collect();
		let multi_qubit_count = occurrences
			.iter()
			.filter(|occ| {
				matches!(
					&occ.operation,
					SemanticOperation::Gate { targets, controls, .. }
						if targets.len().saturating_add(controls.len()) >= 2
				)
			})
			.count();
		let operations = region
			.schedule()
			.iter()
			.map(|&id| (id, t_gates.contains(&id)))
			.collect::<Vec<_>>();
		let t_count = t_gates.len();
		drop(t_gates);
		let (dependency_depth, t_depth) = dependency_depths(&operations, &region.dependencies())?;
		Ok(Self {
			t_count: count(t_count)?,
			t_depth: count(t_depth)?,
			multi_qubit_count: count(multi_qubit_count)?,
			dependency_depth: count(dependency_depth)?,
			total_operations: count(nodes)?,
		})
	}

	/// Compute deployment-free Clifford+T structural counts on a `RegionPlan`.
	/// # Errors
	/// Rejects exhausted budget ledger or arithmetic overflow.
	pub fn from_plan(plan: &RegionPlan, ledger: &BudgetLedger) -> Result<Self> {
		let instructions = plan.instructions();
		let _scratch = reserve_depth(ledger, instructions.len(), plan.dependencies().len())?;
		let (dependency_depth, t_depth) = plan.dependency_depths_by(is_t);
		Self::from_slices(instructions, dependency_depth, t_depth)
	}

	/// Compute deployment-free Clifford+T structural counts on a terminal `FusedRegion`.
	/// # Errors
	/// Rejects exhausted budget ledger or arithmetic overflow.
	pub fn from_fused(fused: &FusedRegion, ledger: &BudgetLedger) -> Result<Self> {
		let instructions = fused.instructions();
		let edges = fused.dependencies();
		let _scratch = reserve_depth(ledger, instructions.len(), edges.len())?;
		let operations = instructions
			.iter()
			.map(|i| (i.id(), is_t(i)))
			.collect::<Vec<_>>();
		let (dependency_depth, t_depth) = dependency_depths(&operations, edges)?;
		Self::from_slices(instructions, dependency_depth, t_depth)
	}

	fn from_slices(
		instructions: &[Instruction],
		dependency_depth: usize,
		t_depth: usize,
	) -> Result<Self> {
		let nodes = instructions.len();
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
