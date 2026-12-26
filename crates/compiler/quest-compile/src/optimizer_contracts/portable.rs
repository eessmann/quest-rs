//! Deployment-free portable optimization contracts and orchestration.
use super::{
	ApproximationMode, BudgetLease, BudgetLedger, BudgetUsage, CliffordCost, OptimizationLimits,
	PortableClaimKind, PortableProvenance, PortableScopedClaim, StopReason,
};
use crate::{
	BeamOptions, BoundRegion, ClassicalPass, CompilerError, Error, ExactPass, LinearPass,
	ParityPass, PortablePass, Program, QuantumRegion, Result, StructuredQuantumPass, Verified,
};
use std::{cmp::Ordering, sync::Arc};
mod structured;
use structured::score_verified;

/// Strictly backend-independent selection criteria. No `DeploymentSnapshot`,
/// no `NativeV2`, no opaque MPI trace, and no wall-clock timings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PortableObjective {
	/// Lexicographic `(operation_count, dependency_depth)`.
	ExactReduction,
	/// Deployment-free Clifford+T structural tuple.
	#[default]
	CliffordTStructural,
}

/// Evidence available for one figure in a portable score.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CostLabel {
	/// The figure is known.
	Exact(u64),
	/// The figure cannot exceed this value.
	UpperBound(u64),
	/// There is no established bound.
	Unknown,
}

/// Deployment-free costs in objective comparison order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortableScore {
	ExactReduction {
		operations: CostLabel,
		dependency_depth: CostLabel,
	},
	CliffordT {
		t_count: CostLabel,
		t_depth: CostLabel,
		multi_qubit_count: CostLabel,
		dependency_depth: CostLabel,
		total_operations: CostLabel,
	},
}

impl PortableScore {
	const fn exact_clifford(cost: CliffordCost) -> Self {
		Self::CliffordT {
			t_count: CostLabel::Exact(cost.t_count()),
			t_depth: CostLabel::Exact(cost.t_depth()),
			multi_qubit_count: CostLabel::Exact(cost.multi_qubit_count()),
			dependency_depth: CostLabel::Exact(cost.dependency_depth()),
			total_operations: CostLabel::Exact(cost.total_operations()),
		}
	}

	/// Compare scores lexicographically. Only an exact tie allows a later
	/// figure to decide. Overlapping bounds and unknown figures give `Ok(None)`.
	/// # Errors
	/// Rejects mismatched objective variants.
	pub fn compare(self, other: Self) -> Result<Option<Ordering>> {
		let order = match (self, other) {
			(
				Self::ExactReduction {
					operations: a_ops,
					dependency_depth: a_depth,
				},
				Self::ExactReduction {
					operations: b_ops,
					dependency_depth: b_depth,
				},
			) => compare_figures([(a_ops, b_ops), (a_depth, b_depth)]),
			(
				Self::CliffordT {
					t_count: a_t,
					t_depth: a_td,
					multi_qubit_count: a_multi,
					dependency_depth: a_depth,
					total_operations: a_ops,
				},
				Self::CliffordT {
					t_count: b_t,
					t_depth: b_td,
					multi_qubit_count: b_multi,
					dependency_depth: b_depth,
					total_operations: b_ops,
				},
			) => compare_figures([
				(a_t, b_t),
				(a_td, b_td),
				(a_multi, b_multi),
				(a_depth, b_depth),
				(a_ops, b_ops),
			]),
			_ => return Err(Error::Unsupported("portable objective mismatch")),
		};
		Ok(order)
	}
}

fn compare_figures<const N: usize>(pairs: [(CostLabel, CostLabel); N]) -> Option<Ordering> {
	use CostLabel::{Exact, UpperBound};
	for pair in pairs {
		match pair {
			(Exact(a), Exact(b)) if a == b => {}
			(Exact(a), Exact(b)) => return Some(a.cmp(&b)),
			(UpperBound(a), Exact(b)) if a < b => return Some(Ordering::Less),
			(Exact(a), UpperBound(b)) if a > b => return Some(Ordering::Greater),
			_ => return None,
		}
	}
	Some(Ordering::Equal)
}

/// Immutable configuration for deployment-free portable optimization.
#[derive(Debug, Clone)]
pub struct PortableOptions {
	objective: PortableObjective,
	limits: OptimizationLimits,
	approximation: ApproximationMode,
}

impl Default for PortableOptions {
	fn default() -> Self {
		Self {
			objective: PortableObjective::default(),
			limits: OptimizationLimits::default(),
			approximation: ApproximationMode::Disabled,
		}
	}
}

impl PortableOptions {
	#[must_use]
	pub const fn new(
		objective: PortableObjective,
		limits: OptimizationLimits,
		approximation: ApproximationMode,
	) -> Self {
		Self {
			objective,
			limits,
			approximation,
		}
	}
	#[must_use]
	pub const fn with_objective(mut self, objective: PortableObjective) -> Self {
		self.objective = objective;
		self
	}
	#[must_use]
	pub const fn with_limits(mut self, limits: OptimizationLimits) -> Self {
		self.limits = limits;
		self
	}
	#[must_use]
	pub fn with_approximation(mut self, approximation: ApproximationMode) -> Self {
		self.approximation = approximation;
		self
	}
	#[must_use]
	pub const fn objective(&self) -> PortableObjective {
		self.objective
	}
	#[must_use]
	pub const fn limits(&self) -> OptimizationLimits {
		self.limits
	}
	#[must_use]
	pub const fn approximation(&self) -> &ApproximationMode {
		&self.approximation
	}
}

// The report may outlive the outcome. All of its clones share one copy of
// the selected steps and keep its reservation until the final clone drops.
#[derive(Debug)]
struct ReportSteps {
	steps: Box<[PortableScopedClaim]>,
	_storage: BudgetLease,
}

struct StepReservation(Option<BudgetLease>);

impl StepReservation {
	fn reserve(ledger: &BudgetLedger, length: usize) -> Result<Self> {
		if length == 0 {
			return Ok(Self(None));
		}
		let bytes = length
			.checked_mul(size_of::<PortableScopedClaim>())
			.and_then(|n| {
				n.checked_add(const { size_of::<ReportSteps>() + 2 * size_of::<usize>() })
			})
			.ok_or(Error::StorageLimit)?;
		Ok(Self(Some(ledger.reserve(
			crate::BudgetCategory::Provenance,
			u64::try_from(length).map_err(|_| Error::WorkLimit)?,
			u64::try_from(bytes).map_err(|_| Error::StorageLimit)?,
		)?)))
	}

	fn current(ledger: &BudgetLedger, path: &PortableProvenance) -> Result<Self> {
		Self::reserve(ledger, path.selected_steps().len())
	}

	fn next(
		ledger: &BudgetLedger,
		path: &PortableProvenance,
		publication: &mut BudgetLease,
	) -> Result<Self> {
		// Keep the current path live until both the replacement path and
		// the report's independent copy have been admitted.
		ledger.extend(publication, path.step_bytes()?)?;
		Self::reserve(
			ledger,
			path.selected_steps()
				.len()
				.checked_add(1)
				.ok_or(Error::StorageLimit)?,
		)
	}

	fn publish(self, path: &PortableProvenance) -> Option<Arc<ReportSteps>> {
		self.0.map(|storage| {
			Arc::new(ReportSteps {
				steps: path.selected_steps().into(),
				_storage: storage,
			})
		})
	}
}

/// Read-only accounting report for one deployment-free portable search.
///
/// Clones share the selected steps and source binding. Their reservation
/// remains live in the request ledger until the last report drops.
#[derive(Debug, Clone)]
pub struct PortableSearchReport {
	stop_reason: StopReason,
	source_binding: Option<std::sync::Arc<crate::optimize::SourceBinding>>,
	claim: PortableScopedClaim,
	selected_steps: Option<Arc<ReportSteps>>,
	objective: PortableObjective,
	before_score: Option<PortableScore>,
	after_score: Option<PortableScore>,
	rounds: usize,
	generated: usize,
	admitted: usize,
	generator_budget_exhaustions: usize,
	skipped_notes: &'static [&'static str],
}

impl PortableSearchReport {
	/// Why the search stopped, including the resource that limited an optional proposal.
	#[must_use]
	pub const fn stop_reason(&self) -> StopReason {
		self.stop_reason
	}

	/// Original ideal snapshot and parameter values for a changed bound input.
	#[must_use]
	pub fn source_binding(
		&self,
	) -> Option<(
		crate::RegionSnapshotId,
		&std::collections::BTreeMap<crate::ParameterId, f64>,
	)> {
		self.source_binding
			.as_deref()
			.map(crate::optimize::SourceBinding::view)
	}

	#[must_use]
	pub const fn claim(&self) -> &PortableScopedClaim {
		&self.claim
	}
	#[must_use]
	pub fn selected_steps(&self) -> &[PortableScopedClaim] {
		self.selected_steps
			.as_ref()
			.map_or(&[], |steps| &steps.steps)
	}
	#[must_use]
	pub const fn objective(&self) -> PortableObjective {
		self.objective
	}
	#[must_use]
	pub const fn before_score(&self) -> Option<PortableScore> {
		self.before_score
	}
	#[must_use]
	pub const fn after_score(&self) -> Option<PortableScore> {
		self.after_score
	}
	#[must_use]
	pub const fn rounds(&self) -> usize {
		self.rounds
	}
	#[must_use]
	pub const fn generated(&self) -> usize {
		self.generated
	}
	#[must_use]
	pub const fn admitted(&self) -> usize {
		self.admitted
	}
	#[must_use]
	pub const fn generator_budget_exhaustions(&self) -> usize {
		self.generator_budget_exhaustions
	}
	#[must_use]
	pub const fn skipped_notes(&self) -> &[&'static str] {
		self.skipped_notes
	}
}

/// Publication returned by `PortableOptimizer` or `.optimize_portable()`.
/// Exposes read-only `.ledger()` for live and post-drop ADR 0022 lease inspection.
#[derive(Debug)]
pub struct PortableOutcome<T: crate::PortableStage> {
	staged: crate::Staged<T>,
	budget: BudgetUsage,
	ledger: BudgetLedger,
	report: PortableSearchReport,
	allowance: BudgetLease,
}

impl<T: crate::PortableStage> PortableOutcome<T> {
	#[must_use]
	pub const fn staged(&self) -> &crate::Staged<T> {
		&self.staged
	}
	#[must_use]
	pub const fn value(&self) -> &T {
		self.staged.value()
	}
	#[must_use]
	pub const fn claim(&self) -> &PortableScopedClaim {
		self.staged.claim()
	}
	#[must_use]
	pub const fn provenance(&self) -> &PortableProvenance {
		self.staged.provenance()
	}
	#[must_use]
	pub const fn stop_reason(&self) -> StopReason {
		self.report.stop_reason()
	}
	#[must_use]
	pub const fn budget(&self) -> BudgetUsage {
		self.budget
	}
	#[must_use]
	pub const fn ledger(&self) -> &BudgetLedger {
		&self.ledger
	}
	#[must_use]
	pub const fn report(&self) -> &PortableSearchReport {
		&self.report
	}
	#[must_use]
	pub fn into_staged(self) -> crate::Staged<T> {
		self.staged
	}
	#[must_use]
	pub fn into_value(self) -> T {
		self.staged.into_value()
	}

	pub(crate) fn into_pass_output(self) -> crate::PassOutput<T, PortableSearchReport> {
		let claim = *self.claim();
		let (value, provenance) = self.staged.into_parts();
		crate::PassOutput::new(
			value,
			claim,
			self.report,
			provenance.into_cumulative_error(),
		)
		.with_allowance(self.allowance)
	}
}

/// Orchestrated deployment-free optimizer over portable stages.
/// Never runs numerical fusion or inspects any `DeploymentSnapshot`.
#[derive(Debug)]
pub struct PortableOptimizer<T: crate::PortableStage> {
	staged: crate::Staged<T>,
	options: PortableOptions,
	ledger: BudgetLedger,
	input_allowance: BudgetLease,
}

impl PortableOptimizer<QuantumRegion> {
	/// Admit an unbound parametric `QuantumRegion` for deployment-free optimization.
	/// # Errors
	/// Rejects unsupported global approximation composition or exhausted input budget.
	pub fn from_region(region: QuantumRegion, options: PortableOptions) -> Result<Self> {
		Self::from_staged(crate::Staged::new(region), options)
	}

	/// Admit a `Staged<QuantumRegion>` preserving prior portable provenance.
	/// # Errors
	/// Rejects unsupported global approximation composition or exhausted input budget.
	pub fn from_staged(
		staged: crate::Staged<QuantumRegion>,
		options: PortableOptions,
	) -> Result<Self> {
		let ledger = BudgetLedger::new(options.limits());
		let input_allowance = staged.admit_input(&ledger)?;
		Self::from_region_with_ledger(staged, options, ledger, input_allowance)
	}

	pub(crate) fn from_region_with_ledger(
		staged: crate::Staged<QuantumRegion>,
		options: PortableOptions,
		ledger: BudgetLedger,
		input_allowance: BudgetLease,
	) -> Result<Self> {
		if matches!(options.approximation(), ApproximationMode::Global(_))
			&& staged
				.value()
				.occurrences()
				.iter()
				.any(|occ| !occ.operation.exact_unitary())
		{
			return Err(Error::Unsupported("global approximation composition"));
		}
		Ok(Self {
			staged,
			options,
			ledger,
			input_allowance,
		})
	}
}

impl PortableOptimizer<BoundRegion> {
	/// Admit a `BoundRegion` for deployment-free portable optimization (no terminal fusion).
	/// # Errors
	/// Rejects unsupported global approximation composition or exhausted input budget.
	pub fn from_bound(bound: BoundRegion, options: PortableOptions) -> Result<Self> {
		Self::from_staged(crate::Staged::new(bound), options)
	}

	/// Admit a `Staged<BoundRegion>` preserving prior portable provenance.
	/// # Errors
	/// Rejects unsupported global approximation composition or exhausted input budget.
	pub fn from_staged(
		staged: crate::Staged<BoundRegion>,
		options: PortableOptions,
	) -> Result<Self> {
		let ledger = BudgetLedger::new(options.limits());
		let input_allowance = staged.admit_input(&ledger)?;
		Self::from_bound_with_ledger(staged, options, ledger, input_allowance)
	}

	pub(crate) fn from_bound_with_ledger(
		staged: crate::Staged<BoundRegion>,
		options: PortableOptions,
		ledger: BudgetLedger,
		input_allowance: BudgetLease,
	) -> Result<Self> {
		if matches!(options.approximation(), ApproximationMode::Global(_))
			&& staged
				.value()
				.instructions()
				.iter()
				.any(|inst| inst.operation().contains_non_unitary_or_opaque())
		{
			return Err(Error::Unsupported("global approximation composition"));
		}
		Ok(Self {
			staged,
			options,
			ledger,
			input_allowance,
		})
	}
}

impl PortableOptimizer<Program<Verified>> {
	/// Admit a `Program<Verified>` for deployment-free portable optimization (no terminal fusion).
	/// # Errors
	/// Rejects unsupported global approximation composition or exhausted input budget.
	pub fn from_verified(program: Program<Verified>, options: PortableOptions) -> Result<Self> {
		let ledger = BudgetLedger::new(options.limits());
		let mut storage = ledger.admit_structured(&program, 0)?;
		// Staging clones the program's claims, including all loaded history.
		let bytes =
			u64::try_from(program.provenance().heap_bytes()?).map_err(|_| Error::StorageLimit)?;
		storage.absorb(ledger.reserve(
			crate::BudgetCategory::Provenance,
			bytes.div_ceil(64),
			bytes,
		)?)?;
		Self::from_verified_with_ledger(
			crate::Staged::from_verified(program),
			options,
			ledger,
			storage,
		)
	}

	/// Admit a `Staged<Program<Verified>>` preserving prior portable provenance.
	/// # Errors
	/// Rejects unsupported global approximation composition or exhausted input budget.
	pub fn from_staged(
		staged: crate::Staged<Program<Verified>>,
		options: PortableOptions,
	) -> Result<Self> {
		let ledger = BudgetLedger::new(options.limits());
		let input_allowance = staged.admit_input(&ledger)?;
		Self::from_verified_with_ledger(staged, options, ledger, input_allowance)
	}

	pub(crate) fn from_verified_with_ledger(
		staged: crate::Staged<Program<Verified>>,
		options: PortableOptions,
		ledger: BudgetLedger,
		input_allowance: BudgetLease,
	) -> Result<Self> {
		if matches!(options.approximation(), ApproximationMode::Global(_)) {
			return Err(Error::Unsupported(
				"structured global approximation composition",
			));
		}
		Ok(Self {
			staged,
			options,
			ledger,
			input_allowance,
		})
	}
}

impl<T: crate::PortableStage> PortableOptimizer<T> {
	#[must_use]
	pub const fn options(&self) -> &PortableOptions {
		&self.options
	}
	#[must_use]
	pub const fn ledger(&self) -> &BudgetLedger {
		&self.ledger
	}
}

fn score_reduction(
	ledger: &BudgetLedger,
	nodes: usize,
	edges: usize,
	depth: impl FnOnce() -> usize,
) -> Result<PortableScore> {
	let _scratch = super::cost::reserve_depth(ledger, nodes, edges)?;
	let exact = |value| {
		u64::try_from(value)
			.map(CostLabel::Exact)
			.map_err(|_| Error::Budget("portable score"))
	};
	Ok(PortableScore::ExactReduction {
		operations: exact(nodes)?,
		dependency_depth: exact(depth())?,
	})
}

fn score_region(
	region: &QuantumRegion,
	objective: PortableObjective,
	ledger: &BudgetLedger,
) -> Result<PortableScore> {
	match objective {
		PortableObjective::ExactReduction => score_reduction(
			ledger,
			region.occurrences().len(),
			region.dependency_count(),
			|| region.dependency_depth(),
		),
		PortableObjective::CliffordTStructural => Ok(PortableScore::exact_clifford(
			CliffordCost::from_region(region, ledger)?,
		)),
	}
}

fn score_bound(
	bound: &BoundRegion,
	objective: PortableObjective,
	ledger: &BudgetLedger,
) -> Result<PortableScore> {
	match objective {
		PortableObjective::ExactReduction => score_reduction(
			ledger,
			bound.instructions().len(),
			bound.dependencies().len(),
			|| bound.dependency_depth(),
		),
		PortableObjective::CliffordTStructural => Ok(PortableScore::exact_clifford(
			CliffordCost::from_instructions(bound.instructions(), bound.dependencies(), ledger)?,
		)),
	}
}

impl PortableOptimizer<QuantumRegion> {
	/// Run deterministic deployment-free portable search on an unbound `QuantumRegion`.
	/// # Errors
	/// Rejects invalid search configuration or mandatory admission failure.
	#[allow(clippy::too_many_lines)]
	pub fn search(
		self,
		beam: BeamOptions,
	) -> std::result::Result<PortableOutcome<QuantumRegion>, CompilerError> {
		let objective = self.options.objective();
		let ledger = self.ledger;
		let before_score = score_region(self.staged.value(), objective, &ledger)?;
		let mut best = self.staged;
		let mut best_score = before_score;
		let mut allowance = self.input_allowance;
		let mut steps = StepReservation::current(&ledger, best.provenance())?;
		let mut generated = 0usize;
		let mut admitted = 0usize;
		let mut rounds = 0usize;
		let mut exhausted = 0usize;
		let mut stop_reason = StopReason::Complete;
		let mut last_improved = false;
		'search: for _round in 0..beam.rounds() {
			if generated >= beam.candidates() {
				stop_reason = StopReason::CandidateLimit;
				break;
			}
			rounds = rounds.saturating_add(1);
			let mut improved = false;
			for propose in [
				candidate::<_, ExactPass>,
				candidate::<_, LinearPass>,
				candidate::<_, ParityPass>,
			] {
				if generated >= beam.candidates() {
					stop_reason = StopReason::CandidateLimit;
					break 'search;
				}
				let proposal = match propose(best.value(), &allowance, &ledger) {
					Ok(proposal) => proposal,
					Err(CompilerError::Semantic(Error::Budget(_))) => {
						exhausted = exhausted.saturating_add(1);
						continue;
					}
					Err(error) => {
						stop_reason = optional_stop(error)?;
						break 'search;
					}
				};
				generated = generated.saturating_add(1);
				let Proposal {
					value,
					step,
					storage,
				} = proposal;
				if step.kind() == PortableClaimKind::Unchanged {
					continue;
				}
				let trial = ledger
					.publish_program(
						value.storage_walk_bytes(),
						value.storage_walk_work(),
						storage,
						|walk| value.retained_bytes_with(walk),
					)
					.and_then(|lease| {
						let score = score_region(&value, objective, &ledger)?;
						Ok((score, lease))
					});
				let (score, mut lease) = match trial {
					Ok(result) => result,
					Err(error) => {
						stop_reason = optional_stop(error.into())?;
						break 'search;
					}
				};
				if score.compare(best_score)? != Some(Ordering::Less) {
					continue;
				}
				steps = match StepReservation::next(&ledger, best.provenance(), &mut lease) {
					Ok(reservation) => reservation,
					Err(error) => {
						stop_reason = optional_stop(error.into())?;
						break 'search;
					}
				};
				let (_, mut provenance) = best.into_parts();
				provenance.advance(step, None)?;
				best = crate::Staged::from_parts(value, provenance);
				best_score = score;
				allowance = lease;
				admitted = admitted.saturating_add(1);
				improved = true;
			}
			last_improved = improved;
			if !improved {
				break;
			}
		}

		if last_improved && stop_reason == StopReason::Complete {
			stop_reason = StopReason::RoundLimit;
		} else if exhausted > 0 && stop_reason == StopReason::Complete {
			stop_reason = StopReason::GeneratorLimit;
		}
		let report = PortableSearchReport {
			stop_reason,
			source_binding: None,
			claim: *best.claim(),
			selected_steps: steps.publish(best.provenance()),
			objective,
			before_score: Some(before_score),
			after_score: Some(best_score),
			rounds,
			generated,
			admitted,
			generator_budget_exhaustions: exhausted,
			skipped_notes: &[],
		};
		let budget = ledger.usage();
		Ok(PortableOutcome {
			staged: best,
			budget,
			ledger,
			report,
			allowance,
		})
	}
}

struct BoundSearch<'a> {
	replay: crate::optimize::BoundReplay<'a>,
	_pairs: BudgetLease,
	ideal: PortableOutcome<QuantumRegion>,
}

struct BoundImprovement {
	steps: StepReservation,
	proposal: Proposal<BoundRegion>,
	score: PortableScore,
	binding: std::sync::Arc<crate::optimize::SourceBinding>,
}

impl PortableOptimizer<BoundRegion> {
	fn bound_check(&self, other_metadata: u64) -> Result<BudgetLease> {
		self.ledger.reserve_bound_check(
			self.staged.value(),
			self.input_allowance.bytes().saturating_add(other_metadata),
		)
	}

	fn ideal_search(
		&self,
		beam: BeamOptions,
	) -> std::result::Result<Option<BoundSearch<'_>>, CompilerError> {
		let construction = self.bound_check(0)?;
		let input = self.staged.value();
		let Some(ideal) = crate::beam::bound_as_ideal_region(input)? else {
			return Ok(None);
		};
		let staged = crate::Staged::new(ideal);
		let input_allowance = staged.admit_input(&self.ledger)?;
		let optimizer = PortableOptimizer::from_region_with_ledger(
			staged,
			self.options.clone(),
			self.ledger.clone(),
			input_allowance,
		)?;
		drop(construction);
		let pair_bytes = input
			.binding_storage()
			.len()
			.checked_mul(size_of::<(crate::ParameterId, f64)>())
			.ok_or(Error::StorageLimit)?;
		let pairs = self.ledger.reserve(
			crate::BudgetCategory::Candidate,
			0,
			u64::try_from(pair_bytes).map_err(|_| Error::StorageLimit)?,
		)?;
		let replay = {
			let _check = self.bound_check(optimizer.input_allowance.bytes())?;
			let source = optimizer.staged.value();
			self.ledger.charge_work(source.binding_work_estimate()?)?;
			crate::optimize::BoundReplay::verify(input, source)?
		};
		Ok(Some(BoundSearch {
			replay,
			_pairs: pairs,
			ideal: optimizer.search(beam)?,
		}))
	}

	fn bind_proposal(
		&self,
		search: BoundSearch<'_>,
		before: PortableScore,
	) -> Result<Option<BoundImprovement>> {
		let ideal = search.ideal;
		if ideal.claim().kind() == PortableClaimKind::Unchanged {
			return Ok(None);
		}
		let link = ideal.claim().into_scoped_claim();
		let ledger = &self.ledger;
		let construction = crate::beam::reserve_candidate(ideal.value(), ledger)?;
		ledger.charge_work(ideal.value().binding_work_estimate()?)?;
		// Move only the program. Its publication allowance stays live until
		// the bound candidate has passed every independent check.
		let value = search.replay.bind(ideal.staged.into_value())?;
		let mut storage = ledger.publish_bound(&value, construction)?;
		let score = score_bound(&value, self.options.objective(), ledger)?;
		if score.compare(before)? != Some(Ordering::Less) {
			return Ok(None);
		}
		let _check = self.bound_check(storage.bytes())?;
		let (claim, binding) = search.replay.publish(&value, link, Some(ledger), |count| {
			ledger.charge_work(u64::try_from(count).map_err(|_| Error::WorkLimit)?)
		})?;
		drop(ideal.allowance);
		let step = PortableScopedClaim::from_scoped(claim)?;
		Ok(Some(BoundImprovement {
			steps: StepReservation::next(ledger, self.staged.provenance(), &mut storage)?,
			proposal: Proposal {
				value,
				step,
				storage,
			},
			score,
			binding,
		}))
	}

	/// Run deployment-free portable search on a `BoundRegion` (never runs numerical fusion).
	/// # Errors
	/// Rejects invalid search configuration or mandatory admission failure.
	pub fn search(
		self,
		beam: BeamOptions,
	) -> std::result::Result<PortableOutcome<BoundRegion>, CompilerError> {
		let objective = self.options.objective();
		let before = score_bound(self.staged.value(), objective, &self.ledger)?;
		let mut steps = StepReservation::current(&self.ledger, self.staged.provenance())?;
		let mut report = PortableSearchReport {
			stop_reason: StopReason::Complete,
			source_binding: None,
			claim: *self.staged.claim(),
			selected_steps: None,
			objective,
			before_score: Some(before),
			after_score: Some(before),
			rounds: 0,
			generated: 0,
			admitted: 0,
			generator_budget_exhaustions: 0,
			skipped_notes: &[],
		};
		let trial = match self.ideal_search(beam) {
			Ok(Some(search)) => {
				report.stop_reason = search.ideal.stop_reason();
				report.rounds = search.ideal.report().rounds();
				report.generated = search.ideal.report().generated();
				report.generator_budget_exhaustions =
					search.ideal.report().generator_budget_exhaustions();
				self.bind_proposal(search, before)
					.map_err(CompilerError::from)
			}
			Ok(None) => {
				report.rounds = 1;
				report.generated = 1;
				report.skipped_notes = &["bound region contains conditional or non-liftable ops"];
				Ok(None)
			}
			Err(error) => Err(error),
		};
		let (staged, allowance) = match trial {
			Ok(Some(improvement)) => {
				let Proposal {
					value,
					step,
					storage,
				} = improvement.proposal;
				let (_, mut prov) = self.staged.into_parts();
				prov.advance(step, None)?;
				drop(self.input_allowance);
				steps = improvement.steps;
				report.source_binding = Some(improvement.binding);
				report.after_score = Some(improvement.score);
				report.admitted = 1;
				(crate::Staged::from_parts(value, prov), storage)
			}
			Ok(None) => (self.staged, self.input_allowance),
			Err(error) => {
				report.stop_reason = optional_stop(error)?;
				(self.staged, self.input_allowance)
			}
		};
		report.claim = *staged.claim();
		report.selected_steps = steps.publish(staged.provenance());
		Ok(PortableOutcome {
			staged,
			budget: self.ledger.usage(),
			ledger: self.ledger,
			report,
			allowance,
		})
	}
}

// Only resource exhaustion is optional. Verification errors must still
// reach the caller with their specific cause.
fn optional_stop(error: CompilerError) -> std::result::Result<StopReason, CompilerError> {
	use crate::{StructuredQuantumError, StructuredTerminalError};
	use quest_language::{DiagnosticCause, diagnostic::ResourceKind};
	let circuit = match &error {
		CompilerError::Semantic(cause)
		| CompilerError::Structured(
			StructuredTerminalError::Circuit(cause)
			| StructuredTerminalError::Quantum(StructuredQuantumError::Circuit(cause)),
		) => cause,
		CompilerError::Structured(
			StructuredTerminalError::Language(cause)
			| StructuredTerminalError::Quantum(StructuredQuantumError::Language(cause)),
		) => {
			let resource = match cause {
				crate::LanguageError::Diagnostic(diagnostic) => match diagnostic.cause {
					DiagnosticCause::ResourceLimit(usage) => Some(usage.resource),
					DiagnosticCause::ResourceOverflow(kind) => Some(kind),
					_ => None,
				},
				crate::LanguageError::Semantic(cause) => cause
					.resource
					.map(|usage| usage.resource)
					.or(cause.overflow_resource),
				crate::LanguageError::Budget("quantum storage") => Some(ResourceKind::StorageBytes),
				_ => None,
			};
			return match resource {
				Some(ResourceKind::OptimizationWork) => Ok(StopReason::WorkLimit),
				Some(ResourceKind::StorageBytes) => Ok(StopReason::StorageLimit),
				_ => Err(error),
			};
		}
		#[cfg(any(feature = "workers", feature = "synthesis"))]
		_ => return Err(error),
	};
	match circuit {
		Error::WorkLimit => Ok(StopReason::WorkLimit),
		Error::StorageLimit => Ok(StopReason::StorageLimit),
		_ => Err(error),
	}
}

struct Proposal<T> {
	value: T,
	step: PortableScopedClaim,
	storage: BudgetLease,
}

fn candidate<T: crate::PortableStage, P: PortablePass<T> + Default>(
	input: &T,
	incumbent: &BudgetLease,
	ledger: &BudgetLedger,
) -> std::result::Result<Proposal<T>, CompilerError> {
	// The incumbent keeps the shared matrix payloads alive. Only metadata
	// is copied. Charge one visit per cache line before cloning.
	let bytes = incumbent.bytes();
	let storage = ledger.reserve(crate::BudgetCategory::Candidate, bytes.div_ceil(64), bytes)?;
	let (value, step, storage) = P::default()
		.run(input.clone(), ledger)
		.map_err(Into::into)?
		.into_proposal(storage)?;
	Ok(Proposal {
		value,
		step,
		storage,
	})
}

impl PortableOptimizer<Program<Verified>> {
	/// Run deployment-free classical + exact structured quantum optimization.
	/// # Errors
	/// Rejects invalid search configuration or mandatory verification failure.
	pub fn search(
		self,
		_beam: BeamOptions,
	) -> std::result::Result<PortableOutcome<Program<Verified>>, CompilerError> {
		let objective = self.options.objective();
		let ledger = self.ledger;
		let mut incumbent = score_verified(self.staged.value(), objective, &ledger)?;
		let before_score = Some(incumbent);
		let mut current = self.staged;
		let mut steps = StepReservation::current(&ledger, current.provenance())?;
		let mut allowance = self.input_allowance;
		let mut admitted = 0usize;

		let mut generated = 0usize;
		let mut stop_reason = StopReason::Complete;
		for propose in [
			candidate::<_, ClassicalPass>,
			candidate::<_, StructuredQuantumPass>,
		] {
			let Proposal {
				value: program,
				step,
				storage,
			} = match propose(current.value(), &allowance, &ledger) {
				Ok(proposal) => proposal,
				Err(error) => {
					stop_reason = optional_stop(error)?;
					break;
				}
			};
			generated = generated.saturating_add(1);
			if step.kind() == PortableClaimKind::Unchanged {
				continue;
			}
			// Scoring the input is mandatory. A proposal that runs out of
			// allowance leaves the last admitted snapshot and its score intact.
			let trial = ledger
				.publish_program(
					program.storage_walk_bytes(),
					program.storage_walk_work(),
					storage,
					|walk| {
						program
							.retained_bytes_with(walk)
							.map_err(|_| Error::StorageLimit)
					},
				)
				.and_then(|lease| {
					let score = score_verified(&program, objective, &ledger)?;
					Ok((score.compare(incumbent)? == Some(Ordering::Less))
						.then_some((score, lease)))
				});
			let (score, mut lease) = match trial {
				Ok(Some(improved)) => improved,
				Ok(None) => continue,
				Err(Error::WorkLimit) => {
					stop_reason = StopReason::WorkLimit;
					break;
				}
				Err(Error::StorageLimit) => {
					stop_reason = StopReason::StorageLimit;
					break;
				}
				Err(error) => return Err(error.into()),
			};
			steps = match StepReservation::next(&ledger, current.provenance(), &mut lease) {
				Ok(reservation) => reservation,
				Err(error) => {
					stop_reason = optional_stop(error.into())?;
					break;
				}
			};
			let (_, mut prov) = current.into_parts();
			prov.advance(step, None)?;
			incumbent = score;
			current = crate::Staged::from_parts(program, prov);
			allowance = lease;
			admitted = admitted.saturating_add(1);
		}

		let after_score = Some(incumbent);
		let report = PortableSearchReport {
			stop_reason,
			source_binding: None,
			claim: *current.claim(),
			selected_steps: steps.publish(current.provenance()),
			objective,
			before_score,
			after_score,
			rounds: 1,
			generated,
			admitted,
			generator_budget_exhaustions: 0,
			skipped_notes: &[],
		};
		let budget = ledger.usage();
		Ok(PortableOutcome {
			staged: current,
			budget,
			ledger,
			report,
			allowance,
		})
	}
}
