//! Admit a worker trial while the original checked invocation remains usable.
#[cfg(feature = "workers")]
use super::StructuredZxReport;
use super::{StructuredSynthesisReport, StructuredWorkerError, linear};
use crate::{
	BudgetLease, BudgetLedger, CompilationEvidence, Error, LanguageError, PortableProvenance,
	PortableScopedClaim, RotationGenerator, StructuredRotationSynthesisPass,
	structured::{edit::Editor, source::Invocation, storage::Publication},
};
use quest_language::{semantic::CompileLimits, ssa::VerifiedRoutineProgram as Owner};

type Result<T> = std::result::Result<T, StructuredWorkerError>;

/// Results transferred to the consuming program and pass report together.
pub struct WorkerEdit<R> {
	pub(crate) invocation: Invocation,
	pub(crate) provenance: PortableProvenance,
	pub(crate) evidence: Vec<CompilationEvidence>,
	pub(crate) report: R,
	pub(crate) allowance: BudgetLease,
}

struct Details<'a> {
	claim: crate::ScopedClaim,
	increment: Option<&'a crate::RBig>,
	evidence: Vec<CompilationEvidence>,
	report_bytes: usize,
}

impl Publication<'_> {
	// Length checks walk one row per block and routine. Reserve the full
	// editor and verification allowances only for admitted inputs.
	fn inspect(&self, ledger: &BudgetLedger) -> Result<()> {
		let table = self.input().verified().program();
		let rows = table
			.blocks
			.len()
			.checked_add(table.routines.len())
			.ok_or(Error::WorkLimit)?;
		ledger.charge_work(u64::try_from(rows).map_err(|_| Error::WorkLimit)?)?;
		Ok(())
	}
	pub(crate) fn synthesize_rotations(
		&self,
		pass: StructuredRotationSynthesisPass<'_, impl RotationGenerator>,
		ledger: &BudgetLedger,
	) -> Result<WorkerEdit<StructuredSynthesisReport>> {
		pass.validate_tolerance()?;
		self.inspect(ledger)?;
		let admission = linear::admit(self.input().verified())?;
		let generator = pass.client;
		let limits = pass.limits;
		// Exact replay and deterministic tracing use separate scratch
		// at different times. Hold the larger allowance.
		self.worker(
			ledger,
			limits.bytes.max(64 * 1024 * 1024),
			admission,
			|source, editor| {
				pass.apply(
					source,
					editor,
					&source.captures().exact,
					// reserve_edit has already charged n² for n instructions.
					// A larger candidate also needs (n + growth)² - n².
					|growth| {
						admission
							.1
							.checked_mul(2)
							.and_then(|v| v.checked_add(growth))
							.and_then(|v| v.checked_mul(growth))
							.ok_or_else(|| Error::WorkLimit.into())
					},
					|edited, proofs, work| linear::counts::executions(source, edited, proofs, work),
				)
			},
			|report, trial| {
				// The identifier comes from a caller-supplied generator. Reserve
				// every copy before building historical records.
				let algorithm = if report.rotations.is_empty() {
					""
				} else {
					generator.algorithm()
				};
				let bytes = algorithm
					.len()
					.checked_mul(report.rotations.len())
					.ok_or(Error::StorageLimit)?;
				ledger.extend(
					trial,
					u64::try_from(bytes).map_err(|_| Error::StorageLimit)?,
				)?;
				let evidence = report.evidence(algorithm, limits)?;
				let report_bytes =
					evidence
						.iter()
						.try_fold(size_of::<StructuredSynthesisReport>(), |n, e| {
							// Base and controlled candidates plus ordered interface,
							// outputs and the rational certificate bound.
							n.checked_add(e.retained_bytes().saturating_mul(3))
								.and_then(|n| n.checked_add(65_536))
								.ok_or(Error::StorageLimit)
						})?;
				Ok(Details {
					claim: *report.claim(),
					increment: report.operator_error_bound(),
					evidence,
					report_bytes,
				})
			},
		)
	}

	#[cfg(feature = "workers")]
	pub(crate) fn optimize_zx(
		&self,
		pass: crate::StructuredZxPass<'_>,
		ledger: &BudgetLedger,
	) -> Result<WorkerEdit<StructuredZxReport>> {
		self.inspect(ledger)?;
		let admission = match linear::admit(self.input().verified()) {
			Ok(admission) => admission,
			Err(error) => {
				let report = StructuredZxReport::skipped(self.input().verified(), &error);
				let allowance = self.admit(ledger, report.bytes())?;
				return Ok(WorkerEdit {
					invocation: self.input().clone(),
					provenance: self.provenance().clone(),
					report,
					allowance,
					evidence: vec![],
				});
			}
		};
		self.worker(
			ledger,
			pass.limits.bytes,
			admission,
			|source, editor| pass.apply(source, editor),
			|report, _| {
				Ok(Details {
					claim: *report.claim(),
					increment: None,
					evidence: vec![],
					report_bytes: report.bytes(),
				})
			},
		)
	}

	fn worker<R>(
		&self,
		ledger: &BudgetLedger,
		scratch: usize,
		(bytes, instructions): (usize, usize),
		run: impl FnOnce(&Owner, Editor<'_, Owner>) -> Result<(Owner, (R, usize))>,
		details: impl for<'r> FnOnce(&'r R, &mut BudgetLease) -> Result<Details<'r>>,
	) -> Result<WorkerEdit<R>> {
		let _input = self.admit(ledger, 0)?;
		let compile = CompileLimits::default();
		let mut trial = self.reserve_edit(ledger, compile.storage_bytes)?;
		let scratch = ledger.reserve(
			crate::BudgetCategory::Worker,
			0,
			u64::try_from(scratch).map_err(|_| Error::StorageLimit)?,
		)?;
		let (work, allowance) = ledger.pass_work(2_000_000)?;
		let settings = self
			.input()
			.edit_limits(compile)
			.map_err(LanguageError::from)?;
		let (invocation, (report, spent)) = self.input().transform(|source| {
			let mut editor = Editor::bound(source, linear::reserve(settings, bytes)?, work)?;
			editor.work().charge(instructions)?;
			run(source, editor)
		})?;
		// Keep completed editor work spent even if publication fails.
		allowance.commit(u64::try_from(spent).map_err(|_| Error::WorkLimit)?)?;
		drop(scratch);
		let Details {
			claim,
			increment,
			evidence,
			report_bytes,
		} = details(&report, &mut trial)?;
		let mut provenance = self.provenance().clone();
		provenance.advance(PortableScopedClaim::from_scoped(claim)?, increment)?;
		let candidate = self.edited(&invocation, &provenance, &evidence)?;
		let lease = candidate.publish(ledger, trial, report_bytes, compile.storage_bytes)?;
		Ok(WorkerEdit {
			invocation,
			provenance,
			evidence,
			report,
			allowance: lease,
		})
	}
}

#[cfg(feature = "workers")]
impl StructuredZxReport {
	fn bytes(&self) -> usize {
		// Each window owns at most 128 input and strictly fewer output
		// gates on four wires, together with their occurrence records.
		let base =
			size_of::<Self>().saturating_add(self.accepted.capacity().saturating_mul(128 * 1024));
		self.skipped.iter().fold(base, |bytes, item| {
			bytes
				.saturating_add(64 * 1024)
				.saturating_add(item.reason.capacity())
		})
	}
}
