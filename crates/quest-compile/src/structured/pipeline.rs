//! Conservative composition of analysis, exact SSA cleanup and terminal fusion.
mod forecast;
use crate::{
	BudgetCategory, BudgetLease, BudgetLedger, CostComparison, LanguageError, OptimizationOptions,
	Program, StructuredQuantumOptions, StructuredQuantumReport, StructuredTerminalError,
	StructuredTerminalOutcome, StructuredTerminalReport, TerminalOptions, TerminalStatus, Verified,
};
use forecast::compare;
use quest_language::ssa::{self, QuantumFlow, QuantumFlowLimits, QuantumFlowUsage};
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
fn analyze(program: &Program<Verified>, ledger: &BudgetLedger) -> Result<QuantumFlowUsage> {
	let (work, bytes) = ledger.remaining()?;
	let work = work.min(1_000_000);
	let bytes = bytes.min(64 * 1024 * 1024);
	if work == 0 {
		return Err(crate::Error::WorkLimit.into());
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
		usize::try_from(work).map_err(|_| crate::Error::WorkLimit)?,
		usize::try_from(bytes).map_err(|_| LanguageError::Budget("structured analysis storage"))?,
	)
	.map_err(LanguageError::from)?;
	let analysis = QuantumFlow::analyze(program.ssa(), limits).map_err(LanguageError::from)?;
	let usage = analysis.usage();
	allowance.commit(amount(usage.work)?)?;
	Ok(usage)
}

struct Candidate {
	program: Program<Verified>,
	exact: StructuredQuantumReport,
	proof_bytes: usize,
	lease: BudgetLease,
}

fn proof_bytes(report: &StructuredQuantumReport) -> usize {
	let rewrites = report
		.rewrites
		.capacity()
		.saturating_mul(size_of::<crate::StructuredQuantumRewrite>());
	report.rewrites.iter().fold(rewrites, |bytes, rewrite| {
		bytes
			.saturating_add(
				rewrite
					.inputs
					.capacity()
					.saturating_mul(size_of::<crate::StructuredOccurrence>()),
			)
			.saturating_add(
				rewrite
					.outputs
					.capacity()
					.saturating_mul(size_of::<ssa::ValueId>()),
			)
	})
}

fn exact_candidate(
	program: &Program<Verified>,
	metadata: u64,
	ledger: &BudgetLedger,
) -> Result<Option<Candidate>> {
	super::terminal::charge_verification(program.ssa().program(), ledger)?;
	let (work, bytes) = ledger.remaining()?;
	let work = work.min(1_000_000);
	// The original holds all immutable payloads throughout exact cleanup.
	// Leave room for the final walk of the unchanged payload graph.
	let bytes = bytes
		.saturating_sub(amount(program.storage_walk_bytes())?)
		.min(64 * 1024 * 1024);
	if metadata.saturating_mul(2) > bytes {
		return Err(crate::Error::StorageLimit.into());
	}
	let storage = ledger.reserve(BudgetCategory::Candidate, 0, bytes)?;
	let work_allowance = ledger.reserve_work_allowance(work)?;
	let options = StructuredQuantumOptions {
		work: usize::try_from(work).map_err(|_| crate::Error::WorkLimit)?,
		storage_bytes: usize::try_from(bytes.saturating_sub(metadata))
			.map_err(|_| crate::Error::StorageLimit)?,
		..StructuredQuantumOptions::default()
	};
	let (candidate, exact) = program.clone().optimize_quantum(options)?;
	work_allowance.commit(amount(exact.work)?)?;
	if exact.claim().kind() == crate::PassClaim::Unchanged {
		return Ok(None);
	}
	let proof_bytes = proof_bytes(&exact);
	let lease = ledger.publish_structured(&candidate, storage, proof_bytes, usize::MAX)?;
	Ok(Some(Candidate {
		program: candidate,
		exact,
		proof_bytes,
		lease,
	}))
}

impl StructuredPipelineReport {
	/// Admit the fixed report before moving a previously admitted input.
	pub(crate) fn reserve(ledger: &BudgetLedger) -> crate::Result<BudgetLease> {
		// One Arc and the vector for the two possible skipped stages.
		let fixed = const {
			size_of::<StructuredPipelineReport>()
				+ size_of::<[usize; 2]>()
				+ size_of::<[BudgetLease; 2]>()
				+ size_of::<[StructuredSkippedStage; 2]>()
		};
		ledger.reserve(
			BudgetCategory::Provenance,
			0,
			u64::try_from(fixed).map_err(|_| crate::Error::StorageLimit)?,
		)
	}

	fn finish(
		self,
		program: Program<Verified>,
		input: BudgetLease,
		report: BudgetLease,
	) -> StructuredPipelineOutcome {
		StructuredPipelineOutcome {
			program,
			report: Arc::new(self),
			allowances: vec![input, report],
		}
	}

	fn select(
		&mut self,
		baseline: StructuredTerminalOutcome,
		candidate: Candidate,
		blocks: usize,
		options: &OptimizationOptions,
		ledger: &BudgetLedger,
	) -> Result<StructuredTerminalOutcome> {
		let challenger = candidate.program.fuse_terminal_admitted(
			TerminalOptions::default(),
			options,
			ledger,
			candidate.lease,
			candidate.proof_bytes,
		)?;
		if challenger.report().status() != TerminalStatus::Complete {
			self.status = challenger.report().status();
		}
		match compare(&challenger, &baseline, blocks, options, ledger) {
			Ok(CostComparison::Better) => {
				self.exact = Some(candidate.exact);
				return Ok(challenger);
			}
			Ok(CostComparison::Unscorable) => self
				.skipped
				.push(StructuredSkippedStage::StaticCostComparison),
			Ok(_) => self
				.skipped
				.push(StructuredSkippedStage::NoStrictImprovement),
			Err(error) => self.status = error.exhaustion()?,
		}
		Ok(baseline)
	}
}

impl Program<Verified> {
	/// Run bounded value-flow analysis, exact cleanup and terminal fusion.
	/// Exact candidates and originals receive the same terminal policy. Publish
	/// only when every comparable block is no worse and at least one improves.
	/// Worker search remains available on finite ideal/bound circuit entrypoints.
	/// # Errors
	/// Rejects malformed publications and mandatory admission failure. Optional
	/// exhaustion retains the last fully admitted publication and records its status.
	pub fn optimize_structured(
		self,
		options: &OptimizationOptions,
		ledger: &BudgetLedger,
	) -> Result<StructuredPipelineOutcome> {
		super::terminal::validate_target(&self, options)?;
		let input = ledger.admit_structured(&self, 0)?;
		let report = StructuredPipelineReport::reserve(ledger)?;
		self.optimize_structured_admitted(options, ledger, input, report)
	}

	pub(crate) fn optimize_structured_admitted(
		self,
		options: &OptimizationOptions,
		ledger: &BudgetLedger,
		input: BudgetLease,
		report_lease: BudgetLease,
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
			skipped: Vec::with_capacity(2),
		};
		report.skipped.push(StructuredSkippedStage::WorkerSearch);
		let candidate = analyze(&self, ledger).and_then(|usage| {
			report.flow = Some(usage);
			if options.target().deployment().distributed() {
				report
					.skipped
					.push(StructuredSkippedStage::UnknownCommunication);
				Ok(None)
			} else {
				exact_candidate(&self, input.bytes(), ledger)
			}
		});
		let candidate = match candidate {
			Ok(candidate) => candidate,
			Err(error) => {
				report.status = error.exhaustion()?;
				return Ok(report.finish(self, input, report_lease));
			}
		};
		let baseline =
			self.fuse_terminal_admitted(TerminalOptions::default(), options, ledger, input, 0)?;
		report.status = baseline.report().status();
		let selected = match candidate {
			Some(candidate)
				if !matches!(
					report.status,
					TerminalStatus::WorkLimit | TerminalStatus::StorageLimit
				) =>
			{
				report.select(baseline, candidate, blocks, options, ledger)?
			}
			_ => baseline,
		};
		let (program, terminal, lease) = selected.into_parts();
		report.claim = if let Some(exact) = &report.exact {
			exact.claim().then(*terminal.claim())?
		} else {
			*terminal.claim()
		};
		report.terminal = Some(terminal);
		Ok(report.finish(program, lease, report_lease))
	}
}
