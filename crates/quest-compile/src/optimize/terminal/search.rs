//! Compare orders while keeping the original and the incumbent admitted.
use super::{
	BoundRegion, BudgetCategory, BudgetLease, BudgetLedger, CostComparison, CostProfile, Error,
	FusedOrder, FusionUsage, OccurrenceId, OptimizationTarget, Result, TerminalOptions,
	TerminalPasses, TerminalReport, TerminalStatus, as_u64, fuse_order,
};
use crate::{OptimizerSnapshot, PassClaim, ScopedClaim};

pub struct TerminalSearch {
	pub(crate) report: TerminalReport,
	pub(crate) winner: Option<(BoundRegion, BudgetLease)>,
	pub(super) report_storage: BudgetLease,
}

struct Search<'a> {
	source: &'a BoundRegion,
	target: &'a OptimizationTarget,
	ledger: &'a BudgetLedger,
	options: TerminalOptions,
}

impl TerminalSearch {
	/// The caller owns the source allowance until selection has finished.
	pub(crate) fn run(
		source: &BoundRegion,
		options: TerminalOptions,
		target: &OptimizationTarget,
		ledger: &BudgetLedger,
	) -> Result<Self> {
		let claim = ScopedClaim::unchanged(OptimizerSnapshot::Bound(source.snapshot_id()));
		let mut result = Self {
			report_storage: ledger.reserve(
				BudgetCategory::Candidate,
				0,
				as_u64(size_of::<Self>())?,
			)?,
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
		match search.explore(&mut result) {
			Ok(()) => (),
			Err(Error::WorkLimit) => result.report.status = TerminalStatus::WorkLimit,
			Err(Error::Budget("compiled region storage")) => {
				result.report.fusion.status = crate::FusionStatus::ProgramBytes;
				result.report.status = TerminalStatus::StorageLimit;
			}
			Err(Error::StorageLimit | Error::Budget(_)) => {
				result.report.status = TerminalStatus::StorageLimit;
			}
			Err(Error::Unsupported(_)) => result.report.status = TerminalStatus::Unscorable,
			Err(error) => return Err(error),
		}
		Ok(result)
	}
}

impl Search<'_> {
	fn explore(&self, result: &mut TerminalSearch) -> Result<()> {
		if !matches!(self.target.profile(), CostProfile::NativeV2(_)) {
			return Err(Error::Unsupported("terminal profile"));
		}
		let original = self.target.forecast_bound(self.source, self.ledger)?;
		result.report.original = Some(original.clone());
		result.report.published = Some(original);
		let count = self.source.instructions().len();
		let order_bytes = count
			.checked_mul(size_of::<OccurrenceId>())
			.ok_or(Error::StorageLimit)?;
		let order_storage = self.ledger.reserve(
			BudgetCategory::Candidate,
			as_u64(count)?,
			as_u64(order_bytes)?,
		)?;
		let order = self
			.source
			.instructions()
			.iter()
			.map(crate::Instruction::id)
			.collect::<Vec<_>>();
		let scratch = self.construction_bytes()?;
		self.consider(result, &order, false, scratch)?;
		drop(order);
		drop(order_storage);
		let schedule = self
			.source
			.commutation_schedule(self.options, self.ledger)?;
		if schedule.order().iter().copied().ne(self
			.source
			.instructions()
			.iter()
			.map(crate::Instruction::id))
		{
			self.consider(result, schedule.order(), true, scratch)?;
		}
		Ok(())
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
		// Source clone, replacement instruction buffers, and validation plan.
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

	fn consider(
		&self,
		result: &mut TerminalSearch,
		order: &[OccurrenceId],
		reordered: bool,
		scratch: u64,
	) -> Result<()> {
		let mut storage = self.ledger.reserve(BudgetCategory::Candidate, 0, scratch)?;
		let FusedOrder {
			program,
			matrices,
			provenance,
			fusions,
			unscorable,
		} = fuse_order(
			self.source,
			order,
			self.options,
			self.target,
			self.ledger,
			&mut result.report.fusion,
		)?;
		let report = &mut result.report;
		if unscorable {
			report.status = TerminalStatus::Unscorable;
		}
		if let Some(graph) = provenance {
			storage.absorb(graph)?;
		}
		for (_, product) in matrices {
			storage.absorb(product)?;
		}
		let allowance = self.ledger.publish_bound(&program, storage)?;
		let cost = self.target.forecast_bound(&program, self.ledger)?;
		if !reordered {
			report.baseline = Some(cost.clone());
		}
		let incumbent = report.published.as_ref().ok_or(Error::InvalidId)?;
		match self
			.target
			.compare_in_search(&cost, incumbent, self.ledger)?
		{
			CostComparison::Unscorable => report.status = TerminalStatus::Unscorable,
			CostComparison::Equal | CostComparison::Worse => (),
			CostComparison::Better => {
				let kind = if fusions == 0 {
					PassClaim::ExactAlgebra
				} else {
					PassClaim::NumericalRounding
				};
				report.claim = ScopedClaim::unchanged(report.claim.input())
					.changed(OptimizerSnapshot::Bound(program.snapshot_id()), kind);
				report.fusions = fusions;
				report.reordered = reordered;
				report.published = Some(cost);
				result.winner = Some((program, allowance));
			}
		}
		Ok(())
	}
}
