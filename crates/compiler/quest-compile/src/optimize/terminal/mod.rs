//! Bounded commutation proofs and internal terminal numerical fusion.
mod search;
use super::fusion::{FusionStatus, FusionUsage, MatrixLeases, Order, Prepared};
use crate::{
	BoundGate, BoundRegion, BudgetCategory, BudgetLease, BudgetLedger, Control, CostComparison,
	DependencyKind, Error, FusedRegion, Instruction, OccurrenceId, Operation, OptimizationTarget,
	QubitId, Result, TargetForecast, VerifiedFusionOrder,
};
pub use search::TerminalSearch;
use std::{
	collections::{BTreeMap, BTreeSet},
	sync::Arc,
};

/// Constructor-validated ceilings for one deterministic terminal pass.
#[derive(Debug, Clone, Copy)]
pub struct TerminalOptions {
	window: usize,
	matrix_qubits: usize,
	cluster: usize,
	matrix_bytes: usize,
	provenance_bytes: usize,
}
impl Default for TerminalOptions {
	fn default() -> Self {
		Self {
			window: 64,
			matrix_qubits: 4,
			cluster: 32,
			matrix_bytes: 1024 * 1024,
			provenance_bytes: 64 * 1024 * 1024,
		}
	}
}
impl TerminalOptions {
	/// # Errors
	/// Rejects zero or above-ceiling limits before any search or allocation.
	pub fn new(
		window: usize,
		matrix_qubits: usize,
		cluster: usize,
		matrix_bytes: usize,
		provenance_bytes: usize,
	) -> Result<Self> {
		let hard = Self::default();
		if window == 0
			|| window > hard.window
			|| matrix_qubits == 0
			|| matrix_qubits > hard.matrix_qubits
			|| cluster == 0
			|| cluster > hard.cluster
			|| matrix_bytes == 0
			|| matrix_bytes > hard.matrix_bytes
			|| provenance_bytes == 0
			|| provenance_bytes > hard.provenance_bytes
		{
			return Err(Error::Budget("terminal options"));
		}
		Ok(Self {
			window,
			matrix_qubits,
			cluster,
			matrix_bytes,
			provenance_bytes,
		})
	}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalStatus {
	Complete,
	WorkLimit,
	StorageLimit,
	Unscorable,
}
/// Scores use identical expected executions, deployment and terminal treatment for both orders.
#[derive(Debug)]
pub struct TerminalReport {
	claim: crate::ScopedClaim,
	status: TerminalStatus,
	fusion: FusionUsage,
	original: Option<TargetForecast>,
	baseline: Option<TargetForecast>,
	published: Option<TargetForecast>,
	reordered: bool,
	fusions: usize,
}
impl TerminalReport {
	/// Cumulative matrix work across all attempted orders, including rejected pairs.
	#[must_use]
	pub const fn matrix_work(&self) -> usize {
		self.fusion.matrix_work
	}
	/// Largest single-order peak of distinct inputs, products and temporary matrices.
	#[must_use]
	pub const fn peak_matrix_bytes(&self) -> usize {
		self.fusion.peak
	}
	/// Configured per-order limits, independent of request-wide search completion.
	#[must_use]
	pub const fn fusion_status(&self) -> FusionStatus {
		self.fusion.status
	}
	#[must_use]
	pub const fn status(&self) -> TerminalStatus {
		self.status
	}
	#[must_use]
	pub const fn original_cost(&self) -> Option<&TargetForecast> {
		self.original.as_ref()
	}
	#[must_use]
	pub const fn baseline_terminal_cost(&self) -> Option<&TargetForecast> {
		self.baseline.as_ref()
	}
	#[must_use]
	pub const fn published_cost(&self) -> Option<&TargetForecast> {
		self.published.as_ref()
	}
	#[must_use]
	pub const fn reordered(&self) -> bool {
		self.reordered
	}
	#[must_use]
	pub const fn claim(&self) -> &crate::ScopedClaim {
		&self.claim
	}
	#[must_use]
	pub const fn fusions(&self) -> usize {
		self.fusions
	}
}

fn as_u64(value: usize) -> Result<u64> {
	u64::try_from(value).map_err(|_| Error::Budget("terminal arithmetic"))
}
fn charge(ledger: &BudgetLedger, work: usize) -> Result<()> {
	ledger.reserve(BudgetCategory::Verification, as_u64(work)?, 0)?;
	Ok(())
}
fn gate_interface(op: &Operation) -> Option<(&[QubitId], &[Control])> {
	match op {
		Operation::Gate {
			targets, controls, ..
		} => Some((targets, controls)),
		Operation::GlobalPhase { controls, .. } => Some((&[], controls)),
		_ => None,
	}
}
fn commute(a: &Operation, b: &Operation, ledger: &BudgetLedger, checks: usize) -> Result<bool> {
	let (Some((ta, ca)), Some((tb, cb))) = (gate_interface(a), gate_interface(b)) else {
		return Ok(false);
	};
	let left = ta
		.len()
		.checked_add(ca.len())
		.and_then(|v| v.checked_add(1))
		.ok_or(Error::Budget("commutation work"))?;
	let right = tb
		.len()
		.checked_add(cb.len())
		.and_then(|v| v.checked_add(1))
		.ok_or(Error::Budget("commutation work"))?;
	charge(
		ledger,
		left.checked_mul(right)
			.and_then(|n| n.checked_mul(8))
			.and_then(|n| n.checked_mul(checks))
			.ok_or(Error::Budget("commutation work"))?,
	)?;
	if super::numerical::is_diagonal(a) && super::numerical::is_diagonal(b)
		|| !a.qubits().any(|x| b.qubits().any(|y| x == y))
	{
		return Ok(true);
	}
	if let (Operation::Gate { gate: ga, .. }, Operation::Gate { gate: gb, .. }) = (a, b) {
		if matches!(ga, BoundGate::Id) || matches!(gb, BoundGate::Id) {
			return Ok(true);
		}
		if ta == tb
			&& ca == cb
			&& let Some(axis) = super::axis(ga.kind())
			&& Some(axis) == super::axis(gb.kind())
		{
			return Ok(true);
		}
	}
	// Orthogonal computational projectors commute only when neither payload
	// changes a projector wire. Cross target/control overlap invalidates proof.
	Ok(!ta.iter().any(|q| cb.iter().any(|c| c.qubit() == *q))
		&& !tb.iter().any(|q| ca.iter().any(|c| c.qubit() == *q))
		&& ca.iter().any(|a| {
			cb.iter()
				.any(|b| a.qubit() == b.qubit() && a.state() != b.state())
		}))
}
fn affinity(a: &Operation, b: &Operation) -> u8 {
	match (gate_interface(a), gate_interface(b)) {
		(Some((ta, ca)), Some((tb, cb))) if ta == tb && ca == cb => 0,
		(Some((ta, _)), Some((tb, _))) if ta == tb => 1,
		_ => 2,
	}
}

/// Build and independently check a bounded all-pair commutation proposal.
/// Original numerical matrices, oracle calls and effects are boundaries.
#[expect(
	clippy::too_many_lines,
	reason = "Admission, all-pair precedence, and independent inversion verification form one bounded transaction"
)]
#[expect(
	clippy::indexing_slicing,
	reason = "All indices are constructed from a window bounded by the private 64-operation ceiling"
)]
pub(super) fn commutation_schedule(
	source: &BoundRegion,
	options: TerminalOptions,
	ledger: &BudgetLedger,
) -> Result<(Vec<OccurrenceId>, BudgetLease)> {
	let count = source.instructions().len();
	let bytes = count
		.checked_mul(256)
		.and_then(|n| {
			source
				.dependencies()
				.len()
				.checked_mul(128)
				.and_then(|e| n.checked_add(e))
		})
		.and_then(|n| n.checked_add(16 * 1024))
		.ok_or(Error::Budget("schedule storage"))?;
	let mut allowance =
		ledger.reserve(BudgetCategory::Candidate, as_u64(count)?, as_u64(bytes)?)?;
	charge(
		ledger,
		source
			.dependencies()
			.len()
			.checked_mul(64)
			.ok_or(Error::Budget("schedule work"))?,
	)?;
	let mandatory = source
		.dependencies()
		.iter()
		.filter(|e| e.kind != DependencyKind::Quantum)
		.map(|e| (e.before, e.after))
		.collect::<BTreeSet<_>>();
	let mut order = Vec::new();
	order
		.try_reserve_exact(count)
		.map_err(|_| Error::Budget("schedule allocation"))?;
	let mut start = 0usize;
	while start < count {
		if gate_interface(&source.instructions()[start].operation).is_none() {
			order.push(source.instructions()[start].id);
			start = start
				.checked_add(1)
				.ok_or(Error::Budget("schedule index"))?;
			continue;
		}
		let end = start.saturating_add(options.window).min(count);
		let end = (start..end)
			.find(|i| gate_interface(&source.instructions()[*i].operation).is_none())
			.unwrap_or(end);
		let window = &source.instructions()[start..end];
		let operand_visits = window.iter().try_fold(0usize, |sum, item| {
			let (targets, controls) = gate_interface(&item.operation).ok_or(Error::InvalidId)?;
			sum.checked_add(targets.len())
				.and_then(|n| n.checked_add(controls.len()))
				.and_then(|n| n.checked_add(1))
				.ok_or(Error::Budget("schedule work"))
		})?;
		charge(
			ledger,
			operand_visits
				.checked_mul(window.len())
				.and_then(|n| n.checked_mul(8))
				.ok_or(Error::Budget("schedule work"))?,
		)?;
		let mut edges = [[false; 64]; 64];
		let mut degree = [0usize; 64];
		for later in 0..window.len() {
			for earlier in 0..later {
				if mandatory.contains(&(window[earlier].id, window[later].id))
					|| !commute(
						&window[earlier].operation,
						&window[later].operation,
						ledger,
						1,
					)? {
					edges[earlier][later] = true;
					degree[later] = degree[later]
						.checked_add(1)
						.ok_or(Error::Budget("schedule degree"))?;
				}
			}
		}
		let mut used = [false; 64];
		let mut positions = [0usize; 64];
		let mut previous = None::<usize>;
		for position in 0..window.len() {
			charge(
				ledger,
				window
					.len()
					.checked_mul(8)
					.ok_or(Error::Budget("schedule work"))?,
			)?;
			let choice = (0..window.len())
				.filter(|i| !used[*i] && degree[*i] == 0)
				.min_by_key(|i| {
					(
						previous
							.map_or(0, |p| affinity(&window[p].operation, &window[*i].operation)),
						*i,
					)
				})
				.ok_or(Error::Cycle)?;
			used[choice] = true;
			positions[choice] = position;
			order.push(window[choice].id);
			previous = Some(choice);
			for successor in 0..window.len() {
				if edges[choice][successor] {
					degree[successor] = degree[successor].checked_sub(1).ok_or(Error::Cycle)?;
				}
			}
		}
		// Charge each inversion twice, once for the schedule check here
		// and once for independent publication if both operands survive.
		for later in 0..window.len() {
			for earlier in 0..later {
				if positions[earlier] > positions[later]
					&& (mandatory.contains(&(window[earlier].id, window[later].id))
						|| !commute(
							&window[earlier].operation,
							&window[later].operation,
							ledger,
							2,
						)?) {
					return Err(Error::Unsupported("invalid commutation proposal"));
				}
			}
		}
		start = end;
	}
	drop(mandatory);
	allowance.shrink(as_u64(
		order
			.capacity()
			.checked_mul(size_of::<OccurrenceId>())
			.ok_or(Error::StorageLimit)?,
	)?)?;
	Ok((order, allowance))
}

struct FusedOrder {
	fused: FusedRegion,
	fusions: usize,
	unscorable: bool,
	matrices: MatrixLeases,
	provenance: Option<BudgetLease>,
}

fn fuse_order(
	source: &BoundRegion,
	order: &[OccurrenceId],
	options: TerminalOptions,
	target: &OptimizationTarget,
	ledger: &BudgetLedger,
	usage: FusionUsage,
) -> Result<(FusedOrder, FusionUsage)> {
	let mut usage = usage;
	let mut prepared = Prepared::new(source, usize::MAX, options.provenance_bytes, Some(ledger))?;
	let by_id = source
		.instructions()
		.iter()
		.map(|i| (i.id, i))
		.collect::<BTreeMap<_, _>>();
	let mut next_occurrence = prepared.history.next_occurrence();
	let mut output: Vec<Instruction> = Vec::new();
	output
		.try_reserve_exact(order.len())
		.map_err(|_| Error::Budget("fusion allocation"))?;
	let mut cluster = 0usize;
	let mut window = 0usize;
	let mut budget = Order::new(
		source,
		options.matrix_bytes,
		usize::MAX,
		usize::MAX,
		&mut usage,
		Some(ledger),
	)?;
	let mut fusions = 0usize;
	let mut unscorable = false;
	for id in order {
		let instruction = *by_id.get(id).ok_or(Error::InvalidId)?;
		let eligible = matches!(
			instruction.operation,
			Operation::Gate { .. } | Operation::Numerical { .. }
		);
		if !eligible || window >= options.window {
			cluster = 0;
			window = 0;
		}
		window = window
			.checked_add(1)
			.ok_or(Error::Budget("fusion window"))?;
		if eligible && cluster > 0 && cluster < options.cluster {
			let previous = output.last_mut().ok_or(Error::InvalidId)?;
			if let Some(product) =
				budget.propose(previous, instruction, options.matrix_qubits, |_, _| true)?
			{
				let comparison = compare_pair(
					source.num_qubits(),
					previous,
					instruction,
					product.trial(),
					target,
					ledger,
				)?;
				unscorable |= comparison == CostComparison::Unscorable;
				let id = OccurrenceId {
					owner: previous.id.owner,
					index: next_occurrence,
				};
				if comparison == CostComparison::Better
					&& product.commit(previous, &mut prepared, id)?.is_some()
				{
					next_occurrence = next_occurrence
						.checked_add(1)
						.ok_or(Error::Budget("fusion occurrence identity"))?;
					cluster = cluster
						.checked_add(1)
						.ok_or(Error::Budget("fusion cluster"))?;
					fusions = fusions
						.checked_add(1)
						.ok_or(Error::Budget("fusion count"))?;
					continue;
				}
			}
		}
		output.push(instruction.clone());
		cluster = usize::from(eligible);
	}
	drop(by_id);
	prepared.history.retain_next_occurrence(next_occurrence);
	let (fused, provenance) = publish_order(source, order, output, prepared, fusions)?;
	Ok((
		FusedOrder {
			fused,
			fusions,
			unscorable,
			matrices: budget.into_leases(),
			provenance,
		},
		usage,
	))
}

/// An isolated score has no publication history. Both forecasts borrow
/// only the operands of this attempt and share the same deployment.
fn compare_pair(
	width: usize,
	earlier: &Instruction,
	later: &Instruction,
	product: &Instruction,
	target: &OptimizationTarget,
	ledger: &BudgetLedger,
) -> Result<CostComparison> {
	let before = target.forecast_operations(
		width,
		[earlier.operation(), later.operation()].into_iter(),
		ledger,
	)?;
	let after = target.forecast_operations(width, std::iter::once(product.operation()), ledger)?;
	target.compare_in_search(&after, &before, ledger)
}

fn publish_order(
	source: &BoundRegion,
	order: &[OccurrenceId],
	output: Vec<Instruction>,
	prepared: Prepared,
	fusions: usize,
) -> Result<(FusedRegion, Option<BudgetLease>)> {
	let dependencies =
		prepared
			.trace
			.verify(source, order.iter().copied(), &output, &prepared.history)?;
	if fusions == 0
		&& order
			.iter()
			.copied()
			.eq(source.instructions().iter().map(Instruction::id))
	{
		let identity = VerifiedFusionOrder::identity(source)?;
		return Ok((source.clone().into_fused(identity)?, None));
	}
	let verified =
		VerifiedFusionOrder::verify(source, output, dependencies, Arc::new(prepared.history))?;
	let fused = source.clone().into_fused(verified)?;
	let mut graph = prepared.provenance.ok_or(Error::InvalidId)?;
	graph.shrink(as_u64(fused.provenance().retained_bytes()?)?)?;
	Ok((fused, Some(graph)))
}
