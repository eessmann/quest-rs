//! Select the checked execution and its terminal products together. A losing
//! trial releases only its own resources. No product enters the invocation.
#[cfg(test)]
mod tests;

use super::{
	Result,
	forecast::{BlockCompare, compare_selected, forecast_selected},
	proof_bytes,
};
use crate::{
	BudgetLease, BudgetLedger, CostComparison, Error, OptimizerSnapshot, PassClaim,
	PortableScopedClaim, ScopedClaim, StructuredQuantumOptions, StructuredQuantumReport,
	TargetOptions, TargetSkippedStage, TargetSnapshotId, TerminalStatus, fresh_target_snapshot_id,
	structured::{
		source::Invocation,
		storage::Publication,
		terminal::selection::{self, Selections, Window},
	},
};
use quest_language::ssa;

struct Admitted {
	input: Invocation,
	lease: BudgetLease,
}

pub(in crate::structured::pipeline) struct Choice {
	windows: Selections,
	exact: Option<StructuredQuantumReport>,
	// Drop product witnesses and the report before releasing the publication.
	source: Admitted,
}

impl Choice {
	pub const fn windows(&self) -> &Selections {
		&self.windows
	}
	pub const fn owner(&self) -> &ssa::VerifiedRoutineProgram {
		self.source.input.verified()
	}
}

pub struct CheckedTarget {
	chosen: Choice,
	id: TargetSnapshotId,
	deployment: crate::DeploymentSnapshot,
	profile: crate::CostProfile,
	claim: ScopedClaim,
	status: TerminalStatus,
	skipped: Vec<TargetSkippedStage>,
}

impl CheckedTarget {
	/// Ordinals stay relative to the complete checked selection, even
	/// when a detached procedure has no active physical requirements.
	pub fn reachable_windows(&self) -> impl Iterator<Item = (usize, &Window)> {
		let owner = self.chosen.owner();
		self.windows()
			.iter()
			.enumerate()
			.filter(move |(_, window)| {
				window
					.inputs()
					.first()
					.and_then(|entry| owner.block_handle(entry.block))
					.is_some_and(|handle| owner.reachable(handle))
			})
	}

	/// Each physical product owns fresh matrix storage. The checked
	/// original and edited execution already share a single source lease.
	pub fn retained_bytes(&self) -> crate::Result<usize> {
		let source = self.chosen.source.lease.standalone_bytes()?;
		self.windows().iter().try_fold(source, |n, window| {
			n.checked_add(window.retained_bytes()?)
				.ok_or(Error::StorageLimit)
		})
	}

	/// The VM enumerates gates of this exact execution during publication.
	pub fn displaces(&self, block: ssa::BlockId, index: usize) -> bool {
		self.chosen
			.owner()
			.block_handle(block)
			.is_some_and(|handle| self.chosen.windows.site(handle, index).is_some())
	}

	pub fn forecast(
		&self,
		handle: ssa::BlockHandle,
		target: &crate::OptimizationTarget,
		ledger: &BudgetLedger,
	) -> Result<Option<crate::TargetForecast>> {
		if self.deployment != target.deployment() || self.profile != target.profile() {
			return Err(Error::InvalidId.into());
		}
		forecast_selected(&self.chosen, handle, target, ledger)
	}
	pub fn site(
		&self,
		handle: ssa::BlockHandle,
		index: usize,
	) -> crate::Result<Option<selection::Site<'_>>> {
		self.chosen
			.owner()
			.block(handle)
			.and_then(|b| b.instructions.get(index))
			.ok_or(Error::InvalidId)?;
		Ok(self.chosen.windows.site(handle, index))
	}
	pub const fn deployment(&self) -> crate::DeploymentSnapshot {
		self.deployment
	}
	pub const fn fusion_status(&self) -> Option<crate::FusionStatus> {
		self.chosen.windows.fusion
	}
	pub const fn execution(&self) -> &Invocation {
		&self.chosen.source.input
	}
	pub const fn exact_report(&self) -> Option<&StructuredQuantumReport> {
		self.chosen.exact.as_ref()
	}
	pub const fn id(&self) -> TargetSnapshotId {
		self.id
	}
	pub const fn claim(&self) -> ScopedClaim {
		self.claim
	}
	pub const fn status(&self) -> TerminalStatus {
		self.status
	}
	pub fn windows(&self) -> &[Window] {
		&self.chosen.windows.windows
	}
	pub fn skipped_stages(&self) -> &[TargetSkippedStage] {
		&self.skipped
	}
}

pub struct Trial {
	selected: CheckedTarget,
	fallback: Option<Admitted>,
	initial: ScopedClaim,
}

impl Trial {
	pub const fn selected(&self) -> &CheckedTarget {
		&self.selected
	}

	/// A failed dispatch or report trial cannot publish a product identity.
	/// Keep the original source admitted until the new publication is ready.
	pub fn rollback(self, status: TerminalStatus) -> crate::Result<CheckedTarget> {
		let mut original = self.selected;
		original.chosen.windows = Selections::default();
		original.chosen.exact = None;
		if let Some(input) = self.fallback {
			original.chosen.source = input;
		}
		original.skipped.retain(|s| {
			matches!(
				s,
				TargetSkippedStage::WorkerSearch | TargetSkippedStage::UnknownCommunication
			)
		});
		original.id = fresh_target_snapshot_id()?;
		original.claim = self
			.initial
			.into_terminal(OptimizerSnapshot::Target(original.id), PassClaim::Unchanged);
		original.status = status;
		Ok(original)
	}

	pub fn commit(self) -> CheckedTarget {
		self.selected
	}
}

const REPORT_BYTES: usize = size_of::<Trial>() + size_of::<[TargetSkippedStage; 3]>();
impl Publication<'_> {
	fn exact_trial(&self, ledger: &BudgetLedger) -> Result<Option<Choice>> {
		let settings = StructuredQuantumOptions::default();
		let storage = self.reserve_edit(ledger, settings.storage_bytes)?;
		let (work, allowance) = ledger.pass_work(settings.work)?;
		let (input, report) = self
			.input()
			.optimize_quantum(StructuredQuantumOptions { work, ..settings })?;
		allowance.commit(super::amount(report.work)?)?;
		if report.claim().kind() == PassClaim::Unchanged {
			return Ok(None);
		}
		let mut path = self.provenance().clone();
		path.advance(PortableScopedClaim::from_scoped(*report.claim())?, None)?;
		let lease = self.edited(&input, &path, &[])?.publish(
			ledger,
			storage,
			REPORT_BYTES.saturating_add(proof_bytes(&report)),
			settings.storage_bytes,
		)?;
		Ok(Some(Choice {
			source: Admitted { input, lease },
			exact: Some(report),
			windows: Selections::default(),
		}))
	}

	fn deployment(&self, options: &TargetOptions) -> Result<crate::DeploymentSnapshot> {
		if matches!(options.approximation(), crate::ApproximationMode::Global(_)) {
			return Err(Error::Unsupported("structured global approximation composition").into());
		}
		let owner = self.input().verified();
		if owner.runnable().is_none() {
			return Err(Error::Unsupported("target requires a runnable entry").into());
		}
		let deployment = options.target().deployment();
		let table = owner.program();
		let width = table
			.slots
			.iter()
			.filter(|s| s.region == table.entry)
			.try_fold(0usize, |n, slot| match slot.ty {
				ssa::Type::Qubit(count) => n.checked_add(count).ok_or(Error::StorageLimit),
				_ => Ok(n),
			})?;
		if width != deployment.width() {
			return Err(Error::Budget("optimizer target width").into());
		}
		if owner.requirements().channel()
			&& deployment.kind() != crate::DeploymentKind::DensityMatrix
		{
			return Err(Error::Unsupported("channel requires density deployment").into());
		}
		Ok(deployment)
	}

	pub(crate) fn select_target(
		&self,
		options: &TargetOptions,
		ledger: &BudgetLedger,
	) -> Result<Trial> {
		let deployment = self.deployment(options)?;
		let lease = self.admit(ledger, REPORT_BYTES)?;
		let mut skipped = Vec::with_capacity(3);
		skipped.push(TargetSkippedStage::WorkerSearch);
		let mut chosen = Choice {
			source: Admitted {
				input: self.input().clone(),
				lease,
			},
			exact: None,
			windows: Selections::default(),
		};
		let mut status = TerminalStatus::Complete;
		let mut fallback = None;
		let candidate = if deployment.distributed() {
			skipped.push(TargetSkippedStage::UnknownCommunication);
			None
		} else {
			match self.exact_trial(ledger) {
				Ok(trial) => trial,
				Err(error) => {
					status = error.exhaustion()?;
					None
				}
			}
		};
		if status == TerminalStatus::Complete {
			(chosen.windows, status) = selection::select(chosen.owner(), options, ledger)?;
		}
		if let Some(mut next) = candidate
			&& !matches!(
				status,
				TerminalStatus::WorkLimit | TerminalStatus::StorageLimit
			) {
			let state;
			(next.windows, state) = selection::select(next.owner(), options, ledger)?;
			if state != TerminalStatus::Complete {
				status = state;
			}
			if !matches!(
				state,
				TerminalStatus::StorageLimit | TerminalStatus::WorkLimit
			) {
				match compare_selected(&next, &chosen, options, ledger) {
					Ok(BlockCompare::Cost(CostComparison::Better)) => {
						fallback = Some(chosen.source);
						chosen = next;
					}
					Ok(BlockCompare::Cost(CostComparison::Unscorable)) => {
						skipped.push(TargetSkippedStage::StaticCostComparison);
					}
					Ok(BlockCompare::EffectSequenceChanged) => {
						skipped.push(TargetSkippedStage::EffectSequenceChanged);
					}
					Ok(BlockCompare::Cost(_)) => {
						skipped.push(TargetSkippedStage::NoStrictImprovement);
					}
					Err(error) => status = error.exhaustion()?,
				}
			}
		}
		let id = fresh_target_snapshot_id()?;
		let initial = self.provenance().claim().into_scoped_claim();
		let mut claim = initial;
		if let Some(report) = &chosen.exact {
			claim = claim.compose(*report.claim())?;
		}
		let kind = if chosen.windows.windows.is_empty() {
			PassClaim::Unchanged
		} else {
			PassClaim::NumericalRounding
		};
		claim = claim.into_terminal(OptimizerSnapshot::Target(id), kind);
		Ok(Trial {
			selected: CheckedTarget {
				chosen,
				id,
				deployment,
				profile: options.target().profile(),
				claim,
				status,
				skipped,
			},
			fallback,
			initial,
		})
	}
}
