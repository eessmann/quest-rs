//! A terminal program retains either its admitted schedule or its checked execution.
pub mod finite;
pub mod replay;
#[cfg(test)]
mod tests;

use super::{RegionTarget, TargetPublication, TargetRegion, TargetRegionRef};

use crate::{
	BudgetCategory, BudgetLease, BudgetLedger, DeploymentSnapshot, Error, OptimizerSnapshot,
	ScopedClaim, StructuredOccurrence, StructuredTerminalError, TargetOptions, TargetSkippedStage,
	TargetSnapshotId,
	structured::{CheckedTarget, storage::Publication},
};
use quest_language::{
	ssa,
	vm::{
		InterpreterLimits, RuntimeCause,
		direct::prepared::{self, PreparedDispatch},
	},
};

pub struct StructuredTarget(Body);

#[expect(
	clippy::large_enum_variant,
	reason = "Transfer the admitted finite body without allocating another owner"
)]
enum Body {
	Finite(RegionTarget),
	Structured(Box<Selected>),
}

pub struct Selected {
	dispatch: Dispatch,
	checked: CheckedTarget,
	additional: usize,
}

struct Dispatch {
	prepared: PreparedDispatch,
	width: Option<usize>,
	_lease: BudgetLease,
}

impl Selected {
	pub const fn dispatch(&self) -> &PreparedDispatch {
		&self.dispatch.prepared
	}

	/// Source, records, product storage and reports beyond the checked
	/// snapshot and dispatch that native preparation already admits.
	pub const fn additional_bytes(&self) -> usize {
		self.additional
	}
}

pub type TargetProgram = TargetPublication<StructuredTarget>;

impl From<TargetRegion> for TargetProgram {
	fn from(region: TargetRegion) -> Self {
		Self {
			snapshot_id: region.snapshot_id,
			source_snapshot_id: region.source_snapshot_id,
			target: region.target,
			claim: region.claim,
			selected_steps: region.selected_steps,
			portable_provenance: region.portable_provenance,
			report: region.report,
			stop_reason: region.stop_reason,
			budget: region.budget,
			ledger: region.ledger,
			body: StructuredTarget(Body::Finite(region.body)),
			allowances: region.allowances,
		}
	}
}

impl TargetProgram {
	#[must_use]
	pub fn finite(&self) -> Option<TargetRegionRef<'_>> {
		match &self.body.0 {
			Body::Finite(region) => Some(region.view(self.deployment())),
			Body::Structured(_) => None,
		}
	}

	#[must_use]
	pub fn structured(&self) -> Option<&Selected> {
		match &self.body.0 {
			Body::Finite(_) => None,
			Body::Structured(selected) => Some(selected),
		}
	}

	#[must_use]
	pub const fn fused_window_count(&self) -> usize {
		self.report.fused_windows()
	}

	#[must_use]
	pub const fn num_qubits(&self) -> usize {
		self.deployment().width()
	}

	#[must_use]
	pub fn requires_density_matrix(&self) -> bool {
		match &self.body.0 {
			Body::Finite(region) => region.view(self.deployment()).requires_density,
			Body::Structured(selected) => selected
				.checked
				.execution()
				.verified()
				.requirements()
				.channel(),
		}
	}

	#[must_use]
	pub fn as_target_plan(&self) -> TargetPlanRef<'_> {
		TargetPlanRef {
			deployment: self.deployment(),
			num_qubits: self.num_qubits(),
			claim: self.claim(),
			source_snapshot_id: self.source_snapshot_id(),
			snapshot_id: self.snapshot_id(),
			fused_windows: self.fused_window_count(),
			checked: self.structured().map(|selected| &selected.checked),
		}
	}
}

#[derive(Debug, Clone, Copy)]
pub struct StructuredFusion<'a> {
	pub inputs: &'a [StructuredOccurrence],
	pub interface: &'a [(ssa::SlotId, usize)],
	pub outputs: &'a [ssa::LinearId],
}

#[derive(Clone, Copy)]
pub struct TargetPlanRef<'a> {
	pub deployment: DeploymentSnapshot,
	pub source_snapshot_id: OptimizerSnapshot,
	pub snapshot_id: TargetSnapshotId,
	pub num_qubits: usize,
	pub claim: &'a ScopedClaim,
	pub fused_windows: usize,
	checked: Option<&'a CheckedTarget>,
}

impl<'a> TargetPlanRef<'a> {
	pub fn rewrites(self) -> impl ExactSizeIterator<Item = StructuredFusion<'a>> {
		self.checked
			.map_or(&[][..], CheckedTarget::windows)
			.iter()
			.map(|window| StructuredFusion {
				inputs: window.inputs(),
				interface: window.interface(),
				outputs: window.outputs(),
			})
	}
}

impl Publication<'_> {
	pub(crate) fn publish_target(
		&self,
		options: &TargetOptions,
		original: &PreparedDispatch,
		ledger: &BudgetLedger,
	) -> Result<TargetProgram, StructuredTerminalError> {
		// Reserve the terminal header and both report vectors before selection.
		// The trial already includes the checked owner, source path and witnesses.
		const HEADER: usize = size_of::<TargetProgram>()
			+ size_of::<ScopedClaim>()
			+ size_of::<usize>()
			+ size_of::<Option<usize>>()
			+ size_of::<[TargetSkippedStage; 3]>()
			+ size_of::<[BudgetLease; 2]>();
		let owner = self.input().verified();
		if !owner
			.runnable()
			.is_some_and(|runnable| runnable.owns(original))
		{
			return Err(Error::InvalidId.into());
		}
		let bytes = HEADER
			.checked_add(self.provenance().heap_bytes()?)
			.ok_or(Error::StorageLimit)?;
		let header = ledger.reserve(BudgetCategory::Provenance, 0, amount(bytes)?)?;
		let fallback = Dispatch {
			prepared: original.clone(),
			width: None,
			_lease: ledger.reserve(
				BudgetCategory::Candidate,
				0,
				amount(original.retained_bytes())?,
			)?,
		};
		let trial = self.select_target(options, ledger)?;
		let selection = trial.selected();
		let (checked, dispatch) = if selection.windows().is_empty()
			&& selection.execution().verified().snapshot() == owner.snapshot()
		{
			(trial.commit(), fallback)
		} else {
			match prepare(selection, ledger, original) {
				Ok(dispatch) => {
					drop(fallback);
					(trial.commit(), dispatch)
				}
				Err(error @ (Error::StorageLimit | Error::WorkLimit)) => {
					let status = if matches!(error, Error::StorageLimit) {
						crate::TerminalStatus::StorageLimit
					} else {
						crate::TerminalStatus::WorkLimit
					};
					(trial.rollback(status)?, fallback)
				}
				Err(error) => return Err(error.into()),
			}
		};
		let claim = checked.claim();
		let report = super::TargetOptimizationReport::structured(
			claim,
			checked.status(),
			checked.fusion_status(),
			checked.windows().len(),
			checked
				.exact_report()
				.map_or(0, |report| report.rewrites.len()),
			checked.skipped_stages(),
		);
		let budget = ledger.usage();
		let additional = checked
			.retained_bytes()?
			.checked_add(header.standalone_bytes()?)
			.and_then(|n| n.checked_sub(dispatch.prepared.program_bytes()))
			.ok_or(Error::StorageLimit)?;
		Ok(TargetProgram {
			snapshot_id: checked.id(),
			source_snapshot_id: OptimizerSnapshot::Structured(owner.snapshot()),
			target: options.target().clone(),
			claim,
			selected_steps: vec![claim],
			portable_provenance: self.provenance().clone(),
			report,
			stop_reason: super::StopReason::from_status(checked.status()),
			budget,
			ledger: ledger.clone(),
			body: StructuredTarget(Body::Structured(Box::new(Selected {
				dispatch,
				checked,
				additional,
			}))),
			allowances: vec![header],
		})
	}
}

fn prepare(
	selected: &CheckedTarget,
	ledger: &BudgetLedger,
	original: &PreparedDispatch,
) -> crate::Result<Dispatch> {
	let owner = selected.execution().verified();
	let runnable = owner.runnable().ok_or(Error::InvalidId)?;
	// Exact cleanup and static fusion never add a coherent profile.
	// Charge the original profile storage and both CFG visits before
	// entering the VM's independently bounded publisher.
	let table = owner.program();
	let initial = original
		.retained_bytes()
		.div_ceil(size_of::<usize>())
		.saturating_add(table.blocks.len())
		.saturating_add(table.slots.len());
	ledger.charge_work(amount(initial)?)?;
	for block in &table.blocks {
		ledger.charge_work(amount(block.instructions.len().saturating_mul(2))?)?;
	}
	let mut limits = InterpreterLimits::default();
	limits.storage_bytes = limits
		.storage_bytes
		.min(usize::try_from(ledger.remaining()?.1).map_err(|_| Error::StorageLimit)?);
	let mut lease = ledger.reserve(BudgetCategory::Candidate, 0, amount(limits.storage_bytes)?)?;
	let width = selected
		.reachable_windows()
		.map(|(_, window)| window.interface().len())
		.max();
	limits.storage_bytes =
		replay::remaining(limits.storage_bytes, width.unwrap_or(0)).ok_or(Error::StorageLimit)?;
	let dispatch = if width.is_none() {
		prepared::prepare_dispatch(runnable, limits)
	} else {
		prepared::prepare_projected(runnable, limits, &|block, index| {
			!selected.displaces(block, index)
		})
	}
	.map_err(|error| match error.cause {
		RuntimeCause::StorageLimit | RuntimeCause::Allocation => Error::StorageLimit,
		RuntimeCause::DispatchIdExhausted => Error::Budget("dispatch publication IDs"),
		_ => Error::InvalidId,
	})?;
	lease.shrink(amount(dispatch.retained_bytes())?)?;
	Ok(Dispatch {
		prepared: dispatch,
		width,
		_lease: lease,
	})
}

fn amount(bytes: usize) -> crate::Result<u64> {
	u64::try_from(bytes).map_err(|_| Error::StorageLimit)
}
