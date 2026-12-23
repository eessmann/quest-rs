//! Conservative composition of analysis, exact SSA cleanup and terminal fusion.
mod forecast;
use crate::{
	BudgetCategory, BudgetLease, BudgetLedger, CostComparison, LanguageError, OptimizationOptions,
	Program, StructuredQuantumOptions, StructuredQuantumReport, StructuredTerminalError,
	StructuredTerminalReport, TerminalOptions, TerminalStatus, Verified,
};
use forecast::compare;
use quest_language::{
	semantic::ErrorKind,
	ssa::{self, QuantumFlow, QuantumFlowLimits, QuantumFlowUsage},
};
use std::sync::Arc;

type Result<T> = std::result::Result<T, StructuredTerminalError>;

/// Stages which need an additional structured adapter or a known cost comparison.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StructuredSkippedStage {
	/// Worker beam candidates currently require an ideal or bound finite circuit.
	WorkerSearch,
	/// Runtime communication is unknown and the proposed trace would change.
	UnknownCommunication,
	/// At least one changed block has a dynamic gate or an opaque call.
	StaticCostComparison,
	/// The complete terminal candidate did not strictly improve any block.
	NoStrictImprovement,
}

#[derive(Debug, Clone)]
pub struct StructuredPipelineReport {
	claim: crate::ScopedClaim,
	flow: Option<QuantumFlowUsage>,
	exact: Option<StructuredQuantumReport>,
	terminal: Option<StructuredTerminalReport>,
	status: TerminalStatus,
	skipped: Vec<StructuredSkippedStage>,
}
impl StructuredPipelineReport {
	#[must_use]
	pub const fn claim(&self) -> &crate::ScopedClaim {
		&self.claim
	}
	#[must_use]
	pub const fn flow_usage(&self) -> Option<QuantumFlowUsage> {
		self.flow
	}
	#[must_use]
	pub const fn exact_report(&self) -> Option<&StructuredQuantumReport> {
		self.exact.as_ref()
	}
	#[must_use]
	pub const fn terminal_report(&self) -> Option<&StructuredTerminalReport> {
		self.terminal.as_ref()
	}
	#[must_use]
	pub const fn status(&self) -> TerminalStatus {
		self.status
	}
	#[must_use]
	pub fn skipped_stages(&self) -> &[StructuredSkippedStage] {
		&self.skipped
	}
}

#[derive(Debug)]
pub struct StructuredPipelineOutcome {
	program: Program<Verified>,
	report: Arc<StructuredPipelineReport>,
	allowances: Vec<BudgetLease>,
}
impl StructuredPipelineOutcome {
	#[must_use]
	pub const fn program(&self) -> &Program<Verified> {
		&self.program
	}
	#[must_use]
	pub fn report(&self) -> &StructuredPipelineReport {
		&self.report
	}
	#[must_use]
	pub fn into_program(self) -> Program<Verified> {
		self.program
	}
	pub(crate) fn into_parts(
		self,
	) -> (
		Program<Verified>,
		Arc<StructuredPipelineReport>,
		Vec<BudgetLease>,
	) {
		(self.program, self.report, self.allowances)
	}
}

fn amount(value: usize) -> Result<u64> {
	u64::try_from(value).map_err(|_| LanguageError::Budget("structured pipeline count").into())
}
fn exhausted(error: &StructuredTerminalError) -> Option<TerminalStatus> {
	match error {
		StructuredTerminalError::Circuit(crate::Error::Budget(reason))
		| StructuredTerminalError::Language(LanguageError::Budget(reason)) => {
			Some(if reason.contains("work") {
				TerminalStatus::WorkLimit
			} else {
				TerminalStatus::StorageLimit
			})
		}
		StructuredTerminalError::Quantum(
			crate::StructuredQuantumError::Circuit(crate::Error::Budget(reason))
			| crate::StructuredQuantumError::Language(LanguageError::Budget(reason)),
		) => Some(if reason.contains("work") {
			TerminalStatus::WorkLimit
		} else {
			TerminalStatus::StorageLimit
		}),
		StructuredTerminalError::Language(LanguageError::Semantic(error))
		| StructuredTerminalError::Quantum(crate::StructuredQuantumError::Language(
			LanguageError::Semantic(error),
		)) if error.kind == ErrorKind::Resource => Some(TerminalStatus::StorageLimit),
		_ => None,
	}
}

fn analyze(program: &Program<Verified>, ledger: &BudgetLedger) -> Result<QuantumFlowUsage> {
	let (work, bytes) = ledger.remaining()?;
	let work = work.min(1_000_000);
	let bytes = bytes.min(64 * 1024 * 1024);
	if work == 0 {
		return Err(LanguageError::Budget("structured analysis work").into());
	}
	if bytes == 0 {
		return Err(LanguageError::Budget("structured analysis storage").into());
	}
	let _scratch = ledger.reserve(BudgetCategory::Verification, 0, bytes)?;
	let allowance = ledger.reserve_work_allowance(work)?;
	let limits = QuantumFlowLimits::new(
		1_000_000,
		200_000,
		1_000_000,
		usize::try_from(work).map_err(|_| LanguageError::Budget("structured analysis work"))?,
		usize::try_from(bytes).map_err(|_| LanguageError::Budget("structured analysis storage"))?,
	)
	.map_err(LanguageError::from)?;
	let analysis = QuantumFlow::analyze(program.ssa(), limits).map_err(|error| {
		if error.kind == ErrorKind::Resource && error.message.contains("work") {
			LanguageError::Budget("structured analysis work")
		} else {
			LanguageError::from(error)
		}
	})?;
	let usage = analysis.usage();
	allowance.commit(amount(usage.work)?)?;
	Ok(usage)
}

fn exact_candidate(
	program: &Program<Verified>,
	ledger: &BudgetLedger,
) -> Result<(Program<Verified>, StructuredQuantumReport, BudgetLease)> {
	super::terminal::charge_verification(program.ssa().program(), ledger)?;
	let (work, bytes) = ledger.remaining()?;
	let work = work.min(1_000_000);
	let bytes = bytes.min(64 * 1024 * 1024);
	if amount(
		program
			.retained_bytes()?
			.checked_mul(2)
			.ok_or(LanguageError::Budget("structured exact storage"))?,
	)? > bytes
	{
		return Err(LanguageError::Budget("structured exact storage").into());
	}
	let mut allowance = ledger.reserve(BudgetCategory::Candidate, 0, bytes)?;
	let work_allowance = ledger.reserve_work_allowance(work)?;
	let options = StructuredQuantumOptions {
		work: usize::try_from(work).map_err(|_| LanguageError::Budget("structured exact work"))?,
		storage_bytes: usize::try_from(bytes)
			.map_err(|_| LanguageError::Budget("structured exact storage"))?,
		..StructuredQuantumOptions::default()
	};
	let (candidate, report) = program.clone().optimize_quantum(options)?;
	work_allowance.commit(amount(report.work)?)?;
	let retained = report.rewrites.iter().try_fold(
		candidate
			.retained_bytes()?
			.checked_add(std::mem::size_of::<StructuredQuantumReport>())
			.and_then(|bytes| {
				bytes.checked_add(
					report
						.rewrites
						.capacity()
						.checked_mul(std::mem::size_of::<crate::StructuredQuantumRewrite>())?,
				)
			})
			.ok_or(LanguageError::Budget("structured exact report"))?,
		|bytes, rewrite| {
			bytes
				.checked_add(
					rewrite
						.inputs
						.capacity()
						.checked_mul(std::mem::size_of::<crate::StructuredOccurrence>())
						.ok_or(LanguageError::Budget("structured exact report"))?,
				)
				.and_then(|bytes| {
					bytes.checked_add(
						rewrite
							.outputs
							.capacity()
							.checked_mul(std::mem::size_of::<ssa::ValueId>())?,
					)
				})
				.ok_or(LanguageError::Budget("structured exact report"))
		},
	)?;
	allowance.shrink(amount(retained)?)?;
	Ok((candidate, report, allowance))
}

impl Program<Verified> {
	/// Run bounded value-flow analysis, exact cleanup and terminal fusion.
	/// Exact candidates and originals receive the same terminal policy. Publish
	/// only when every comparable block is no worse and at least one improves.
	/// Worker search remains available on finite ideal/bound circuit entrypoints.
	/// # Errors
	/// Rejects malformed publications; deterministic exhaustion retains the last
	/// fully admitted publication and records an incomplete status.
	#[expect(
		clippy::too_many_lines,
		reason = "Keep transactional stage selection and proof ownership together"
	)]
	pub fn optimize_structured(
		self,
		options: &OptimizationOptions,
		ledger: &BudgetLedger,
	) -> Result<StructuredPipelineOutcome> {
		super::terminal::validate_target(&self, options)?;
		let blocks = self.ssa().blocks().len();
		let mut report = StructuredPipelineReport {
			claim: crate::ScopedClaim::unchanged(crate::OptimizerSnapshot::Structured(
				self.ssa().snapshot(),
			)),
			flow: None,
			exact: None,
			terminal: None,
			status: TerminalStatus::Complete,
			skipped: vec![StructuredSkippedStage::WorkerSearch],
		};
		let input = ledger.reserve(
			BudgetCategory::Candidate,
			0,
			amount(self.retained_bytes()?)?,
		)?;
		let original = |program, report| StructuredPipelineOutcome {
			program,
			report: Arc::new(report),
			allowances: vec![input],
		};
		match analyze(&self, ledger) {
			Ok(usage) => report.flow = Some(usage),
			Err(error) => {
				let Some(status) = exhausted(&error) else {
					return Err(error);
				};
				report.status = status;
				return Ok(original(self, report));
			}
		}
		let candidate = if options.target().deployment().distributed() {
			report
				.skipped
				.push(StructuredSkippedStage::UnknownCommunication);
			None
		} else {
			match exact_candidate(&self, ledger) {
				Ok(candidate) => Some(candidate),
				Err(error) => {
					let Some(status) = exhausted(&error) else {
						return Err(error);
					};
					report.status = status;
					return Ok(original(self, report));
				}
			}
		};
		let copy = match ledger.reserve(
			BudgetCategory::Candidate,
			0,
			amount(self.retained_bytes()?)?,
		) {
			Ok(copy) => copy,
			Err(error) => {
				report.status = TerminalStatus::StorageLimit;
				if !matches!(error, crate::Error::Budget(_)) {
					return Err(error.into());
				}
				return Ok(original(self, report));
			}
		};
		let baseline = match self
			.clone()
			.fuse_terminal(TerminalOptions::default(), options, ledger)
		{
			Ok(baseline) => baseline,
			Err(error) => {
				let Some(status) = exhausted(&error) else {
					return Err(error);
				};
				report.status = status;
				return Ok(original(self, report));
			}
		};
		drop(copy);
		report.claim = *baseline.report().claim();
		report.terminal = Some(baseline.report().clone());
		report.status = baseline.report().status();
		if let Some((candidate, exact_report, allowance)) = candidate {
			let outcome = match candidate.fuse_terminal(TerminalOptions::default(), options, ledger)
			{
				Ok(outcome) => outcome,
				Err(error) => {
					let Some(status) = exhausted(&error) else {
						return Err(error);
					};
					report.status = status;
					let (program, allowances) = baseline.into_parts();
					return Ok(StructuredPipelineOutcome {
						program,
						report: Arc::new(report),
						allowances,
					});
				}
			};
			if outcome.report().status() != TerminalStatus::Complete {
				report.status = outcome.report().status();
			}
			match compare(
				outcome.program(),
				baseline.program(),
				blocks,
				options,
				ledger,
			) {
				Ok(CostComparison::Better) => {
					report.claim = exact_report.claim().then(*outcome.report().claim())?;
					report.terminal = Some(outcome.report().clone());
					report.status = outcome.report().status();
					report.exact = Some(exact_report);
					let (program, mut allowances) = outcome.into_parts();
					allowances.push(allowance);
					return Ok(StructuredPipelineOutcome {
						program,
						report: Arc::new(report),
						allowances,
					});
				}
				Ok(CostComparison::Unscorable) => report
					.skipped
					.push(StructuredSkippedStage::StaticCostComparison),
				Ok(_) => report
					.skipped
					.push(StructuredSkippedStage::NoStrictImprovement),
				Err(error) => {
					let Some(status) = exhausted(&error) else {
						return Err(error);
					};
					report.status = status;
				}
			}
		}
		let (program, allowances) = baseline.into_parts();
		Ok(StructuredPipelineOutcome {
			program,
			report: Arc::new(report),
			allowances,
		})
	}
}
