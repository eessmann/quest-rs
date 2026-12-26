//! Compare orders while keeping the original and incumbent admitted.
//! Returns all updates by value with zero out-parameters.
use super::{
	BoundRegion, BudgetCategory, BudgetLease, BudgetLedger, CostComparison, Error, FusedOrder,
	FusedRegion, FusionUsage, OccurrenceId, OptimizationTarget, Result, TerminalOptions,
	TerminalReport, TerminalStatus, as_u64, commutation_schedule, fuse_order,
};
use crate::{CostProfile, OptimizerSnapshot, PassClaim, ScopedClaim};

pub struct TerminalSearch {
	pub(crate) report: TerminalReport,
	pub(crate) winner: Option<(FusedRegion, BudgetLease)>,
	pub(super) _report_storage: BudgetLease,
}

struct Search<'a> {
	source: &'a BoundRegion,
	target: &'a OptimizationTarget,
	ledger: &'a BudgetLedger,
	options: TerminalOptions,
}

struct State {
	report: TerminalReport,
	winner: Option<(FusedRegion, BudgetLease)>,
}

impl TerminalSearch {
	/// Run terminal commutation + fusion for a full-width bound region.
	pub(crate) fn run(
		source: &BoundRegion,
		options: TerminalOptions,
		target: &OptimizationTarget,
		ledger: &BudgetLedger,
	) -> Result<Self> {
		if target.deployment().width() != source.num_qubits() {
			return Err(Error::Budget("terminal target width"));
		}
		Self::run_embedded(source, options, target, ledger)
	}

	/// Run terminal commutation + fusion for an embedded fragment whose width fits `target`.
	pub(crate) fn run_embedded(
		source: &BoundRegion,
		options: TerminalOptions,
		target: &OptimizationTarget,
		ledger: &BudgetLedger,
	) -> Result<Self> {
		if source.num_qubits() > target.deployment().width() {
			return Err(Error::Budget("terminal embedded width"));
		}
		let claim = ScopedClaim::unchanged(OptimizerSnapshot::Bound(source.snapshot_id()));
		let report_storage =
			ledger.reserve(BudgetCategory::Candidate, 0, as_u64(size_of::<Self>())?)?;
		let initial = State {
			report: TerminalReport {
				claim,
				status: TerminalStatus::Complete,
				fusion: FusionUsage {
					peak: source.matrix_bytes(),
					..FusionUsage::default()
				},
				original: None,
				baseline: None,
				published: None,
				reordered: false,
				fusions: 0,
			},
			winner: None,
		};
		let search = Search {
			source,
			target,
			ledger,
			options,
		};
		let state = match search.explore(initial) {
			Ok(state) => state,
			Err((mut state, error)) => match error {
				Error::WorkLimit => {
					state.report.status = TerminalStatus::WorkLimit;
					state
				}
				Error::Budget("compiled region storage" | "fused region storage") => {
					state.report.fusion.status = crate::FusionStatus::ProgramBytes;
					state.report.status = TerminalStatus::StorageLimit;
					state
				}
				Error::StorageLimit | Error::Budget(_) => {
					state.report.status = TerminalStatus::StorageLimit;
					state
				}
				Error::Unsupported(_) => {
					state.report.status = TerminalStatus::Unscorable;
					state
				}
				other => return Err(other),
			},
		};
		Ok(Self {
			report: state.report,
			winner: state.winner,
			_report_storage: report_storage,
		})
	}
}

impl Search<'_> {
	#[allow(clippy::result_large_err)]
	fn explore(&self, mut state: State) -> std::result::Result<State, (State, Error)> {
		if !matches!(self.target.profile(), CostProfile::NativeV2(_)) {
			return Err((state, Error::Unsupported("terminal profile")));
		}
		let original = match self.target.forecast_bound(self.source, self.ledger) {
			Ok(value) => value,
			Err(err) => return Err((state, err)),
		};
		state.report.original = Some(original.clone());
		state.report.published = Some(original);
		let count = self.source.instructions().len();
		let order_bytes = match count
			.checked_mul(size_of::<OccurrenceId>())
			.ok_or(Error::StorageLimit)
		{
			Ok(value) => value,
			Err(err) => return Err((state, err)),
		};
		let order_storage = match (|| -> Result<BudgetLease> {
			self.ledger.reserve(
				BudgetCategory::Candidate,
				as_u64(count)?,
				as_u64(order_bytes)?,
			)
		})() {
			Ok(value) => value,
			Err(err) => return Err((state, err)),
		};
		let order = self
			.source
			.instructions()
			.iter()
			.map(crate::Instruction::id)
			.collect::<Vec<_>>();
		let scratch = match self.construction_bytes() {
			Ok(value) => value,
			Err(err) => return Err((state, err)),
		};
		state = self.consider(state, &order, false, scratch)?;
		drop(order);
		drop(order_storage);
		let (scheduled, _lease) = match commutation_schedule(self.source, self.options, self.ledger)
		{
			Ok(value) => value,
			Err(err) => return Err((state, err)),
		};
		if scheduled.iter().copied().ne(self
			.source
			.instructions()
			.iter()
			.map(crate::Instruction::id))
		{
			state = self.consider(state, &scheduled, true, scratch)?;
		}
		Ok(state)
	}

	fn construction_bytes(&self) -> Result<u64> {
		let _walk = self.ledger.reserve(
			BudgetCategory::Verification,
			as_u64(self.source.storage_walk_work())?,
			as_u64(self.source.storage_walk_bytes())?,
		)?;
		let metadata = self
			.source
			.retained_bytes()?
			.checked_sub(self.source.matrix_bytes())
			.and_then(|bytes| bytes.checked_sub(self.source.provenance().retained_bytes().ok()?))
			.ok_or(Error::StorageLimit)?;
		// Source bindings, replacement instruction buffers and validation scratch.
		// Additional per-occurrence space covers the by-ID index, lease vector
		// and operand vectors for a merged interface. Payloads are leased separately.
		let bytes = metadata
			.checked_mul(3)
			.and_then(|bytes| {
				bytes.checked_add(self.source.instructions().len().checked_mul(1024)?)
			})
			.ok_or(Error::StorageLimit)?;
		as_u64(bytes)
	}

	#[allow(clippy::result_large_err)]
	fn consider(
		&self,
		mut state: State,
		order: &[OccurrenceId],
		reordered: bool,
		scratch: u64,
	) -> std::result::Result<State, (State, Error)> {
		let mut storage = match self.ledger.reserve(BudgetCategory::Candidate, 0, scratch) {
			Ok(value) => value,
			Err(err) => return Err((state, err)),
		};
		let (
			FusedOrder {
				fused,
				matrices,
				provenance,
				fusions,
				unscorable,
			},
			fusion_usage,
		) = match fuse_order(
			self.source,
			order,
			self.options,
			self.target,
			self.ledger,
			state.report.fusion,
		) {
			Ok(value) => value,
			Err(err) => return Err((state, err)),
		};
		state.report.fusion = fusion_usage;
		if unscorable {
			state.report.status = TerminalStatus::Unscorable;
		}
		if let Some(graph) = provenance
			&& let Err(err) = storage.absorb(graph)
		{
			return Err((state, err));
		}
		for (_, product) in matrices {
			if let Err(err) = storage.absorb(product) {
				return Err((state, err));
			}
		}
		let allowance = match self.ledger.publish_fused(&fused, storage) {
			Ok(value) => value,
			Err(err) => return Err((state, err)),
		};
		let cost = match self.target.forecast_fused(&fused, self.ledger) {
			Ok(value) => value,
			Err(err) => return Err((state, err)),
		};
		if !reordered {
			state.report.baseline = Some(cost.clone());
		}
		let Some(incumbent) = state.report.published.as_ref() else {
			return Err((state, Error::InvalidId));
		};
		let comparison = match self.target.compare_in_search(&cost, incumbent, self.ledger) {
			Ok(value) => value,
			Err(err) => return Err((state, err)),
		};
		match comparison {
			CostComparison::Unscorable => state.report.status = TerminalStatus::Unscorable,
			CostComparison::Equal | CostComparison::Worse => (),
			CostComparison::Better => {
				let kind = if fusions == 0 {
					PassClaim::ExactAlgebra
				} else {
					PassClaim::NumericalRounding
				};
				state.report.claim = ScopedClaim::unchanged(state.report.claim.input())
					.changed(OptimizerSnapshot::Fused(fused.snapshot_id()), kind);
				state.report.fusions = fusions;
				state.report.reordered = reordered;
				state.report.published = Some(cost);
				state.winner = Some((fused, allowance));
			}
		}
		Ok(state)
	}
}
