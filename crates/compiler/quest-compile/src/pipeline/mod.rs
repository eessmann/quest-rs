//! Composable portable pass algebra (`Staged<T>`, `PortablePass<T>`, pipelines)
//! and the thin one-for-one typed ergonomic layer on top.
use crate::{
	BeamOptions, BoundRegion, BudgetLedger, CompilerError, Error, ExactOptions, ExactPasses,
	FusedRegion, FusionOptions, LanguageError, LinearOptions, LinearPasses, LinearReport,
	NumericalPasses, OptimizationReport, OptimizationTarget, OptimizerSnapshot, ParameterId,
	ParityOptions, ParityPasses, ParityReport, PortableOptimizer, PortableOptions, PortableOutcome,
	PortableProvenance, PortableScopedClaim, PortableSearchReport, Program, QuantumRegion, RBig,
	Result, ScopedClaim, SimulatorProfile, StructuredQuantumOptions, StructuredQuantumReport,
	TargetOptimizer, TargetOptions, TargetProgram, TargetRegion, Verified, classical,
};
use quest_language::vm::RunInputs;

mod sealed {
	pub trait Sealed {
		fn admit_snapshot(&self, ledger: &crate::BudgetLedger)
		-> crate::Result<crate::BudgetLease>;
	}
	pub struct Admitted<T> {
		pub(super) value: T,
		pub(super) allowance: crate::BudgetLease,
	}
	impl<T: super::PortableStage> Admitted<T> {
		pub(super) fn new(value: T, ledger: &crate::BudgetLedger) -> crate::Result<Self> {
			Ok(Self {
				allowance: value.admit_snapshot(ledger)?,
				value,
			})
		}
	}
	pub trait SealedPass<T: super::PortableStage> {
		// Standalone passes keep the copy alive during the pass. A search
		// takes over this lease as its incumbent instead of admitting it again.
		fn run_staged(
			self,
			input: Admitted<T>,
			ledger: &crate::BudgetLedger,
		) -> Result<super::PassOutput<T, Self::Report>, crate::CompilerError>
		where
			Self: super::PortablePass<T> + Sized,
		{
			self.run(input.value, ledger).map_err(Into::into)
		}
	}
}

/// Sealed marker trait for portable IR representations that carry a `PortableProvenance`.
pub trait PortableStage: sealed::Sealed + Clone {
	fn snapshot(&self) -> OptimizerSnapshot;
}

impl sealed::Sealed for QuantumRegion {
	fn admit_snapshot(&self, ledger: &BudgetLedger) -> Result<crate::BudgetLease> {
		ledger.admit_program(
			self.storage_walk_bytes(),
			self.storage_walk_work(),
			0,
			|walk| self.retained_bytes_with(walk),
		)
	}
}
impl PortableStage for QuantumRegion {
	fn snapshot(&self) -> OptimizerSnapshot {
		OptimizerSnapshot::Region(self.snapshot_id())
	}
}

impl sealed::Sealed for BoundRegion {
	fn admit_snapshot(&self, ledger: &BudgetLedger) -> Result<crate::BudgetLease> {
		ledger.admit_bound(self, 0)
	}
}
impl PortableStage for BoundRegion {
	fn snapshot(&self) -> OptimizerSnapshot {
		OptimizerSnapshot::Bound(self.snapshot_id())
	}
}

impl sealed::Sealed for Program<Verified> {
	fn admit_snapshot(&self, ledger: &BudgetLedger) -> Result<crate::BudgetLease> {
		ledger.admit_structured(self, 0)
	}
}
impl PortableStage for Program<Verified> {
	fn snapshot(&self) -> OptimizerSnapshot {
		OptimizerSnapshot::Structured(self.ssa().snapshot())
	}
}

/// Immutable, `Clone`able first-class stage value pairing a portable IR with
/// its unbroken `PortableProvenance`.
#[derive(Debug, Clone)]
pub struct Staged<T: PortableStage> {
	value: T,
	provenance: PortableProvenance,
}

/// Failure of a staged pass or pipeline. Carries the last fully admitted
/// `Staged<T>` by value — zero out-parameters.
#[derive(Debug, thiserror::Error)]
#[error("pass `{pass}` failed: {cause}")]
pub struct StageError<T: PortableStage> {
	pub pass: &'static str,
	pub completed: Staged<T>,
	#[source]
	pub cause: CompilerError,
}

impl<T: PortableStage> StageError<T> {
	#[must_use]
	pub fn into_completed(self) -> Staged<T> {
		self.completed
	}
	#[must_use]
	pub fn into_parts(self) -> (Staged<T>, &'static str, CompilerError) {
		(self.completed, self.pass, self.cause)
	}
}

/// Output of one verified portable pass. A search retains its publication
/// allowance until the caller consumes the output or drops it.
#[derive(Debug)]
pub struct PassOutput<T: PortableStage, R> {
	value: T,
	claim: PortableScopedClaim,
	report: R,
	error_bound: Option<RBig>,
	allowance: Option<crate::BudgetLease>,
}

impl<T: PortableStage, R> PassOutput<T, R> {
	pub(crate) const fn new(
		value: T,
		claim: PortableScopedClaim,
		report: R,
		error_bound: Option<RBig>,
	) -> Self {
		Self {
			value,
			claim,
			report,
			error_bound,
			allowance: None,
		}
	}

	pub(crate) fn with_allowance(mut self, allowance: crate::BudgetLease) -> Self {
		self.allowance = Some(allowance);
		self
	}

	// Local search hands construction storage directly to the publication
	// walk. Even if the candidate grew, no allowance drops between the two.
	pub(crate) fn into_proposal(
		self,
		mut storage: crate::BudgetLease,
	) -> Result<(T, PortableScopedClaim, crate::BudgetLease)> {
		storage.absorb(self.allowance.ok_or(Error::InvalidId)?)?;
		Ok((self.value, self.claim, storage))
	}
	#[must_use]
	pub const fn value(&self) -> &T {
		&self.value
	}
	#[must_use]
	pub const fn claim(&self) -> &PortableScopedClaim {
		&self.claim
	}
	#[must_use]
	pub const fn report(&self) -> &R {
		&self.report
	}
	#[must_use]
	pub const fn error_bound(&self) -> Option<&RBig> {
		self.error_bound.as_ref()
	}
	#[must_use]
	pub fn into_parts(self) -> (T, PortableScopedClaim, R) {
		(self.value, self.claim, self.report)
	}
}

/// Sealed seam for verified, target-free transformations on `T`.
pub trait PortablePass<T: PortableStage>: sealed::SealedPass<T> {
	type Report;
	type Error: Into<CompilerError>;

	fn name(&self) -> &'static str;
	/// # Errors
	/// Reports pass-specific admission, budget, or verification failure.
	fn run(
		self,
		input: T,
		ledger: &BudgetLedger,
	) -> std::result::Result<PassOutput<T, Self::Report>, Self::Error>;
}

/// One-shot standalone pass execution directly on raw portable IR types.
pub trait PortablePassExt: PortableStage + Sized {
	/// # Errors
	/// Reports pass-specific admission, budget, or verification failure.
	fn run_pass<P: PortablePass<Self>>(
		self,
		pass: P,
		ledger: &BudgetLedger,
	) -> std::result::Result<PassOutput<Self, P::Report>, P::Error>;
}

impl<T: PortableStage> PortablePassExt for T {
	fn run_pass<P: PortablePass<Self>>(
		self,
		pass: P,
		ledger: &BudgetLedger,
	) -> std::result::Result<PassOutput<Self, P::Report>, P::Error> {
		pass.run(self, ledger)
	}
}

impl<T: PortableStage> Staged<T> {
	#[must_use]
	pub fn new(value: T) -> Self {
		let snapshot = value.snapshot();
		Self {
			value,
			provenance: PortableProvenance::unchanged(snapshot),
		}
	}

	pub(crate) fn admit_input(&self, ledger: &BudgetLedger) -> Result<crate::BudgetLease> {
		let mut storage = self.value.admit_snapshot(ledger)?;
		let bytes =
			u64::try_from(self.provenance.heap_bytes()?).map_err(|_| Error::StorageLimit)?;
		ledger.extend(&mut storage, bytes)?;
		Ok(storage)
	}

	pub(crate) const fn from_parts(value: T, provenance: PortableProvenance) -> Self {
		Self { value, provenance }
	}

	#[must_use]
	pub const fn value(&self) -> &T {
		&self.value
	}
	#[must_use]
	pub const fn provenance(&self) -> &PortableProvenance {
		&self.provenance
	}
	#[must_use]
	pub const fn claim(&self) -> &PortableScopedClaim {
		self.provenance.claim()
	}
	#[must_use]
	pub fn into_value(self) -> T {
		self.value
	}
	#[must_use]
	pub fn into_parts(self) -> (T, PortableProvenance) {
		(self.value, self.provenance)
	}

	/// Apply any standalone pass or portable search, composing its
	/// `PortableScopedClaim`, step list, and cumulative error bound automatically.
	/// On failure, `StageError<T>` returns the prior admitted `Staged<T>` by value.
	/// # Errors
	/// Returns `StageError<T>` containing the untouched prior `Staged<T>` and error cause.
	#[allow(clippy::result_large_err)]
	pub fn apply<P: PortablePass<T>>(
		mut self,
		pass: P,
		ledger: &BudgetLedger,
	) -> std::result::Result<(Self, P::Report), StageError<T>> {
		let pass_name = pass.name();
		// Keep the original and its matrix references live for rollback.
		// Advance the provenance only after the new claim composes.
		let trial = (|| {
			let mut rollback = self.value.admit_snapshot(ledger)?;
			let bytes = rollback.bytes();
			ledger.extend(
				&mut rollback,
				u64::try_from(self.provenance.heap_bytes()?).map_err(|_| Error::StorageLimit)?,
			)?;
			let copy =
				ledger.reserve(crate::BudgetCategory::Candidate, bytes.div_ceil(64), bytes)?;
			let input = sealed::Admitted {
				value: self.value.clone(),
				allowance: copy,
			};
			let output = pass.run_staged(input, ledger)?;
			if output.claim.kind() != crate::PortableClaimKind::Unchanged {
				ledger.extend(&mut rollback, self.provenance.step_bytes()?)?;
			}
			self.provenance
				.advance(output.claim, output.error_bound.as_ref())?;
			Ok::<_, CompilerError>((output.value, output.report))
		})();
		match trial {
			Ok((value, report)) => Ok((
				Self {
					value,
					provenance: self.provenance,
				},
				report,
			)),
			Err(cause) => Err(StageError {
				pass: pass_name,
				completed: self,
				cause,
			}),
		}
	}
}

impl Staged<Program<Verified>> {
	/// Lift a verified structured program preserving its own `PortableProvenance`.
	#[must_use]
	pub fn from_verified(program: Program<Verified>) -> Self {
		let provenance = program.provenance().clone();
		Self {
			value: program,
			provenance,
		}
	}

	/// Explicit complete specialization of all remaining `input` interfaces.
	/// # Errors
	/// Rejects missing, unknown, or incompatible inputs.
	pub fn specialize(self, inputs: &RunInputs) -> std::result::Result<Self, LanguageError> {
		let mut provenance = self.provenance;
		let specialized = self.value.specialize(inputs)?;
		provenance
			.reanchor_after_transition(OptimizerSnapshot::Structured(specialized.ssa().snapshot()));
		Ok(Self {
			value: specialized,
			provenance,
		})
	}

	/// Explicit partial specialization; omitted `input` interfaces stay dynamic.
	/// # Errors
	/// Rejects unknown or incompatible inputs.
	pub fn specialize_partial(
		self,
		inputs: &RunInputs,
	) -> std::result::Result<Self, LanguageError> {
		let mut provenance = self.provenance;
		let specialized = self.value.specialize_partial(inputs)?;
		provenance
			.reanchor_after_transition(OptimizerSnapshot::Structured(specialized.ssa().snapshot()));
		Ok(Self {
			value: specialized,
			provenance,
		})
	}

	/// Compile into a strictly target-free `Program<Executable>` carrying `PortableProvenance`.
	/// # Errors
	/// Rejects budget exhaustion or dispatch publication failures.
	pub fn into_executable(self) -> std::result::Result<Program<crate::Executable>, LanguageError> {
		let (mut program, provenance) = self.into_parts();
		program.set_provenance(provenance);
		program.compile()
	}
}

impl Staged<QuantumRegion> {
	/// Explicit parameter binding preserving the pre-bind `PortableScopedClaim`.
	/// # Errors
	/// Rejects missing, duplicate, foreign, or nonfinite bindings.
	pub fn bind(self, bindings: &[(ParameterId, f64)]) -> Result<Staged<BoundRegion>> {
		let mut provenance = self.provenance;
		let bound = self.value.bind(bindings)?;
		provenance.reanchor_after_transition(OptimizerSnapshot::Bound(bound.snapshot_id()));
		Ok(Staged {
			value: bound,
			provenance,
		})
	}
}

impl Staged<BoundRegion> {
	/// Lossless lowering to `Staged<Program<Verified>>`, retaining finite provenance and claims.
	/// # Errors
	/// Rejects incompatible operands or SSA verification failures.
	pub fn into_verified(self) -> std::result::Result<Staged<Program<Verified>>, LanguageError> {
		let (bound, mut provenance) = self.into_parts();
		let mut verified = Program::<crate::Constructed>::from_bound_region(bound)?.verify()?;
		provenance
			.reanchor_after_transition(OptimizerSnapshot::Structured(verified.ssa().snapshot()));
		verified.set_provenance(provenance.clone());
		Ok(Staged {
			value: verified,
			provenance,
		})
	}

	/// Convenience lowering straight to strictly target-free `Program<Executable>`.
	/// # Errors
	/// Rejects lowering or verification failures.
	pub fn into_executable(self) -> std::result::Result<Program<crate::Executable>, LanguageError> {
		self.into_verified()?.into_executable()
	}

	/// Explicit opt-in portable heuristic (ADR 0020). Strictly terminal.
	/// # Errors
	/// Rejects invalid inputs or exhausted fusion budgets.
	pub fn fuse_portable(
		self,
		options: FusionOptions,
		profile: SimulatorProfile,
	) -> Result<(FusedRegion, ScopedClaim, OptimizationReport)> {
		let (bound, provenance) = self.into_parts();
		let base_claim = provenance.claim().into_scoped_claim();
		let (fused, report) = bound.fuse_with_profile(options, profile)?;
		let claim = base_claim.into_terminal(
			OptimizerSnapshot::Fused(fused.snapshot_id()),
			report.claim().kind(),
		);
		Ok((fused, claim, report))
	}

	/// Enter strictly post-bind, strictly terminal target optimization.
	/// # Errors
	/// Rejects mismatched deployment, channel-on-state-vector, or exhausted admission budget.
	pub fn into_target_optimizer(
		self,
		options: TargetOptions,
	) -> Result<TargetOptimizer<crate::RegionOptimizerInput>> {
		TargetOptimizer::from_staged(self, options)
	}
}

// --- Standalone pass structs ---

fn finite_scratch(
	input: &QuantumRegion,
	ledger: &BudgetLedger,
	parity: Option<ParityOptions>,
) -> Result<crate::BudgetLease> {
	let mut scratch = crate::beam::reserve_candidate(input, ledger)?;
	// Account for rebuilding and checking dependencies and both report
	// depth walks. The local work counter covers only the rewrite itself.
	let visits = input
		.occurrences()
		.len()
		.saturating_add(input.dependency_count());
	ledger.charge_work(
		u64::try_from(visits)
			.map_err(|_| Error::WorkLimit)?
			.saturating_mul(3 * 64),
	)?;
	if let Some(options) = parity {
		// The parity pass holds at most one window of exact coefficients.
		let count = input
			.occurrences()
			.len()
			.min(options.linear.max_window_operations);
		let bytes = options
			.max_coefficient_bits
			.div_ceil(8)
			.saturating_mul(64)
			.saturating_add(4096)
			.saturating_mul(count.saturating_add(1))
			.min(options.linear.max_bytes);
		ledger.extend(
			&mut scratch,
			u64::try_from(bytes).map_err(|_| Error::StorageLimit)?,
		)?;
	}
	Ok(scratch)
}

// Generators supply the measured work and their independently established
// claim. Only successful passes refund unused work.
fn settle_pass(
	allowance: crate::WorkAllowance,
	work: usize,
	claim: ScopedClaim,
) -> Result<PortableScopedClaim> {
	allowance.commit(u64::try_from(work).map_err(|_| Error::WorkLimit)?)?;
	PortableScopedClaim::from_scoped(claim)
}

#[derive(Debug, Clone, Copy, Default)]
pub struct ExactPass(pub ExactOptions);
impl sealed::SealedPass<QuantumRegion> for ExactPass {}
impl PortablePass<QuantumRegion> for ExactPass {
	type Report = OptimizationReport;
	type Error = Error;
	fn name(&self) -> &'static str {
		"exact"
	}
	fn run(
		self,
		input: QuantumRegion,
		ledger: &BudgetLedger,
	) -> Result<PassOutput<QuantumRegion, OptimizationReport>> {
		let scratch = finite_scratch(&input, ledger, None)?;
		let (max_work, allowance) = ledger.pass_work(self.0.max_work)?;
		let (value, report) =
			input.optimize_exact_with_options(ExactOptions { max_work, ..self.0 })?;
		let claim = settle_pass(allowance, report.work, *report.claim())?;
		Ok(PassOutput::new(value, claim, report, None).with_allowance(scratch))
	}
}

#[derive(Debug, Clone, Copy, Default)]
pub struct LinearPass(pub LinearOptions);
impl sealed::SealedPass<QuantumRegion> for LinearPass {}
impl PortablePass<QuantumRegion> for LinearPass {
	type Report = LinearReport;
	type Error = Error;
	fn name(&self) -> &'static str {
		"linear"
	}
	fn run(
		self,
		input: QuantumRegion,
		ledger: &BudgetLedger,
	) -> Result<PassOutput<QuantumRegion, LinearReport>> {
		let scratch = finite_scratch(&input, ledger, None)?;
		let (max_work, allowance) = ledger.pass_work(self.0.max_work)?;
		let (value, report) = input.optimize_linear(LinearOptions { max_work, ..self.0 })?;
		let claim = settle_pass(allowance, report.work, *report.claim())?;
		Ok(PassOutput::new(value, claim, report, None).with_allowance(scratch))
	}
}

#[derive(Debug, Clone, Copy, Default)]
pub struct ParityPass(pub ParityOptions);
impl sealed::SealedPass<QuantumRegion> for ParityPass {}
impl PortablePass<QuantumRegion> for ParityPass {
	type Report = ParityReport;
	type Error = Error;
	fn name(&self) -> &'static str {
		"parity"
	}
	fn run(
		self,
		input: QuantumRegion,
		ledger: &BudgetLedger,
	) -> Result<PassOutput<QuantumRegion, ParityReport>> {
		let scratch = finite_scratch(&input, ledger, Some(self.0))?;
		let (max_work, allowance) = ledger.pass_work(self.0.linear.max_work)?;
		let (value, report) = input.optimize_parity(ParityOptions {
			linear: LinearOptions {
				max_work,
				..self.0.linear
			},
			..self.0
		})?;
		let claim = settle_pass(allowance, report.work, *report.claim())?;
		Ok(PassOutput::new(value, claim, report, None).with_allowance(scratch))
	}
}

/// Exact rational-pi parity folding over a `BoundRegion`.
#[derive(Debug, Clone, Copy, Default)]
pub struct BoundParityPass(pub ParityOptions);
impl sealed::SealedPass<BoundRegion> for BoundParityPass {
	fn run_staged(
		self,
		input: sealed::Admitted<BoundRegion>,
		ledger: &BudgetLedger,
	) -> std::result::Result<PassOutput<BoundRegion, ParityReport>, CompilerError> {
		Ok(self.run_admitted(input, ledger)?)
	}
}
impl PortablePass<BoundRegion> for BoundParityPass {
	type Report = ParityReport;
	type Error = Error;
	fn name(&self) -> &'static str {
		"bound_parity"
	}
	fn run(
		self,
		input: BoundRegion,
		ledger: &BudgetLedger,
	) -> Result<PassOutput<BoundRegion, ParityReport>> {
		self.run_admitted(sealed::Admitted::new(input, ledger)?, ledger)
	}
}

impl BoundParityPass {
	fn run_admitted(
		self,
		admitted: sealed::Admitted<BoundRegion>,
		ledger: &BudgetLedger,
	) -> Result<PassOutput<BoundRegion, ParityReport>> {
		let input = admitted.value;
		let metadata = admitted.allowance.bytes();
		let unchanged = |input: BoundRegion| {
			let report = ParityReport::new(
				OptimizerSnapshot::Bound(input.snapshot_id()),
				input.instructions().len(),
				std::sync::Arc::clone(input.provenance_arc()),
			);
			let claim = PortableScopedClaim::from_scoped(*report.claim())?;
			Ok(PassOutput::new(input, claim, report, None).with_allowance(admitted.allowance))
		};
		ledger.charge_work(
			u64::try_from(input.dependencies().len()).map_err(|_| Error::WorkLimit)?,
		)?;
		if input
			.dependencies()
			.iter()
			.any(|e| e.kind == crate::DependencyKind::Explicit)
		{
			return unchanged(input);
		}

		// Even a declined probe may reconstruct every preceding occurrence.
		// Its cost is independent of the subsequent linear window limits.
		let _construction = ledger.reserve_bound_check(&input, metadata)?;
		let Some(ideal) = crate::beam::bound_as_ideal_region(&input)? else {
			return unchanged(input);
		};
		let max_bytes = u64::try_from(self.0.linear.max_bytes).map_err(|_| Error::StorageLimit)?;
		let storage = ledger.reserve(crate::BudgetCategory::Candidate, 0, max_bytes)?;
		let (max_work, work) = ledger.pass_work(self.0.linear.max_work)?;
		let mut options = self.0;
		options.linear.max_work = max_work;
		let (value, report) = crate::optimize::replayed_parity(
			&ideal,
			&input,
			0,
			options,
			input.limits().max_operations,
			Some(ledger),
		)?;
		let claim = settle_pass(work, report.work, *report.claim())?;
		let allowance = ledger.publish_bound(&value, storage)?;
		Ok(PassOutput::new(value, claim, report, None).with_allowance(allowance))
	}
}

/// Search from the current snapshot. The claim, steps and error bound
/// cover only this pass. The program and the enclosing stage retain their
/// respective histories across the search.
#[derive(Debug, Clone)]
pub struct PortableBeamPass(pub PortableOptions, pub BeamOptions);
impl PortablePass<QuantumRegion> for PortableBeamPass {
	type Report = PortableSearchReport;
	type Error = CompilerError;
	fn name(&self) -> &'static str {
		"portable_beam"
	}
	fn run(
		self,
		input: QuantumRegion,
		ledger: &BudgetLedger,
	) -> std::result::Result<PassOutput<QuantumRegion, PortableSearchReport>, CompilerError> {
		sealed::SealedPass::run_staged(self, sealed::Admitted::new(input, ledger)?, ledger)
	}
}

impl sealed::SealedPass<QuantumRegion> for PortableBeamPass {
	fn run_staged(
		self,
		input: sealed::Admitted<QuantumRegion>,
		ledger: &BudgetLedger,
	) -> std::result::Result<PassOutput<QuantumRegion, PortableSearchReport>, CompilerError> {
		let outcome = PortableOptimizer::from_region_with_ledger(
			Staged::new(input.value),
			self.0,
			ledger.clone(),
			input.allowance,
		)?
		.search(self.1)?;
		Ok(outcome.into_pass_output())
	}
}

impl PortablePass<BoundRegion> for PortableBeamPass {
	type Report = PortableSearchReport;
	type Error = CompilerError;
	fn name(&self) -> &'static str {
		"portable_bound_beam"
	}
	fn run(
		self,
		input: BoundRegion,
		ledger: &BudgetLedger,
	) -> std::result::Result<PassOutput<BoundRegion, PortableSearchReport>, CompilerError> {
		sealed::SealedPass::run_staged(self, sealed::Admitted::new(input, ledger)?, ledger)
	}
}

impl sealed::SealedPass<BoundRegion> for PortableBeamPass {
	fn run_staged(
		self,
		input: sealed::Admitted<BoundRegion>,
		ledger: &BudgetLedger,
	) -> std::result::Result<PassOutput<BoundRegion, PortableSearchReport>, CompilerError> {
		let outcome = PortableOptimizer::from_bound_with_ledger(
			Staged::new(input.value),
			self.0,
			ledger.clone(),
			input.allowance,
		)?
		.search(self.1)?;
		Ok(outcome.into_pass_output())
	}
}

impl PortablePass<Program<Verified>> for PortableBeamPass {
	type Report = PortableSearchReport;
	type Error = CompilerError;
	fn name(&self) -> &'static str {
		"portable_structured_beam"
	}
	fn run(
		self,
		input: Program<Verified>,
		ledger: &BudgetLedger,
	) -> std::result::Result<PassOutput<Program<Verified>, PortableSearchReport>, CompilerError>
	{
		sealed::SealedPass::run_staged(self, sealed::Admitted::new(input, ledger)?, ledger)
	}
}

impl sealed::SealedPass<Program<Verified>> for PortableBeamPass {
	fn run_staged(
		self,
		input: sealed::Admitted<Program<Verified>>,
		ledger: &BudgetLedger,
	) -> std::result::Result<PassOutput<Program<Verified>, PortableSearchReport>, CompilerError>
	{
		// The program carries its existing history through each rewrite.
		// Only the new steps and their error increment compose at apply().
		let outcome = PortableOptimizer::from_verified_with_ledger(
			Staged::new(input.value),
			self.0,
			ledger.clone(),
			input.allowance,
		)?
		.search(self.1)?;
		Ok(outcome.into_pass_output())
	}
}

// Both passes check their own working set and independently verify the
// transformed graph under the same configured byte ceiling. Hold it in
// addition to the input and candidate, and charge even cyclic SSA bodies.
fn structured_scratch(
	input: &Program<Verified>,
	ledger: &BudgetLedger,
	bytes: usize,
) -> std::result::Result<crate::BudgetLease, CompilerError> {
	crate::structured::charge_verification(input.ssa().program(), ledger)?;
	Ok(ledger.reserve(
		crate::BudgetCategory::Verification,
		0,
		u64::try_from(bytes)
			.map_err(|_| Error::StorageLimit)?
			.checked_add(input.provenance().step_bytes()?)
			.ok_or(Error::StorageLimit)?,
	)?)
}

#[derive(Debug, Clone, Copy, Default)]
pub struct ClassicalPass(pub classical::OptimizationLimits);
impl sealed::SealedPass<Program<Verified>> for ClassicalPass {}
impl PortablePass<Program<Verified>> for ClassicalPass {
	type Report = classical::OptimizationReport;
	type Error = CompilerError;
	fn name(&self) -> &'static str {
		"classical"
	}
	fn run(
		self,
		input: Program<Verified>,
		ledger: &BudgetLedger,
	) -> std::result::Result<
		PassOutput<Program<Verified>, classical::OptimizationReport>,
		CompilerError,
	> {
		let scratch = structured_scratch(&input, ledger, self.0.storage_bytes)?;
		let (work, allowance) = ledger.pass_work(self.0.work)?;
		let limits = classical::OptimizationLimits { work, ..self.0 };
		let (value, report) = input.optimize_classical(limits).map_err(|err| {
			CompilerError::Structured(crate::StructuredTerminalError::Language(err))
		})?;
		let claim = settle_pass(allowance, report.work, *report.claim())?;
		Ok(PassOutput::new(value, claim, report, None).with_allowance(scratch))
	}
}

#[derive(Debug, Clone, Copy, Default)]
pub struct StructuredQuantumPass(pub StructuredQuantumOptions);
impl sealed::SealedPass<Program<Verified>> for StructuredQuantumPass {}
impl PortablePass<Program<Verified>> for StructuredQuantumPass {
	type Report = StructuredQuantumReport;
	type Error = CompilerError;
	fn name(&self) -> &'static str {
		"structured_quantum"
	}
	fn run(
		self,
		input: Program<Verified>,
		ledger: &BudgetLedger,
	) -> std::result::Result<PassOutput<Program<Verified>, StructuredQuantumReport>, CompilerError>
	{
		let scratch = structured_scratch(&input, ledger, self.0.storage_bytes)?;
		let (work, allowance) = ledger.pass_work(self.0.work)?;
		let options = StructuredQuantumOptions { work, ..self.0 };
		let (value, report) = input
			.optimize_quantum(options)
			.map_err(crate::StructuredTerminalError::Quantum)
			.map_err(CompilerError::Structured)?;
		let claim = settle_pass(allowance, report.work, *report.claim())?;
		Ok(PassOutput::new(value, claim, report, None).with_allowance(scratch))
	}
}

/// Single-qubit rotation synthesis pass over a `QuantumRegion`.
#[cfg(any(feature = "workers", feature = "synthesis"))]
#[derive(Debug)]
pub struct RotationSynthesisPass<'a, G: crate::RotationGenerator> {
	pub client: &'a G,
	pub epsilon_per_rotation: f64,
	pub seed: u64,
	pub limits: quest_math::Limits,
}
#[cfg(any(feature = "workers", feature = "synthesis"))]
impl<G: crate::RotationGenerator> sealed::SealedPass<QuantumRegion>
	for RotationSynthesisPass<'_, G>
{
}
#[cfg(any(feature = "workers", feature = "synthesis"))]
impl<G: crate::RotationGenerator> PortablePass<QuantumRegion> for RotationSynthesisPass<'_, G> {
	type Report = crate::SynthesisReport;
	type Error = crate::WorkerError;
	fn name(&self) -> &'static str {
		"rotation_synthesis"
	}
	fn run(
		self,
		input: QuantumRegion,
		_ledger: &BudgetLedger,
	) -> std::result::Result<PassOutput<QuantumRegion, crate::SynthesisReport>, crate::WorkerError>
	{
		let (value, report) = crate::RotationSynthesisPasses::synthesize_rotations(
			input,
			self.client,
			self.epsilon_per_rotation,
			self.seed,
			self.limits,
		)?;
		let claim = PortableScopedClaim::from_scoped(*report.claim())?;
		let error_bound = report.operator_error_bound().cloned();
		Ok(PassOutput::new(value, claim, report, error_bound))
	}
}

/// Single-qubit rotation synthesis pass over a `Program<Verified>`.
#[cfg(any(feature = "workers", feature = "synthesis"))]
#[derive(Debug)]
pub struct StructuredRotationSynthesisPass<'a, G: crate::RotationGenerator> {
	pub client: &'a G,
	pub epsilon_per_rotation: f64,
	pub seed: u64,
	pub limits: quest_math::Limits,
}
#[cfg(any(feature = "workers", feature = "synthesis"))]
impl<G: crate::RotationGenerator> sealed::SealedPass<Program<Verified>>
	for StructuredRotationSynthesisPass<'_, G>
{
}
#[cfg(any(feature = "workers", feature = "synthesis"))]
impl<G: crate::RotationGenerator> PortablePass<Program<Verified>>
	for StructuredRotationSynthesisPass<'_, G>
{
	type Report = crate::StructuredSynthesisReport;
	type Error = crate::StructuredWorkerError;
	fn name(&self) -> &'static str {
		"structured_rotation_synthesis"
	}
	fn run(
		self,
		input: Program<Verified>,
		_ledger: &BudgetLedger,
	) -> std::result::Result<
		PassOutput<Program<Verified>, crate::StructuredSynthesisReport>,
		crate::StructuredWorkerError,
	> {
		let (value, report) = input.synthesize_rotations(
			self.client,
			self.epsilon_per_rotation,
			self.seed,
			self.limits,
		)?;
		let claim = PortableScopedClaim::from_scoped(*report.claim())?;
		let error_bound = report.operator_error_bound().cloned();
		Ok(PassOutput::new(value, claim, report, error_bound))
	}
}

/// Exact ZX region simplification pass over a `QuantumRegion`.
#[cfg(feature = "workers")]
#[derive(Debug)]
pub struct ZxPass<'a> {
	pub client: &'a crate::optimizer::Client,
	pub seed: u64,
	pub limits: quest_math::Limits,
}
#[cfg(feature = "workers")]
impl sealed::SealedPass<QuantumRegion> for ZxPass<'_> {}
#[cfg(feature = "workers")]
impl PortablePass<QuantumRegion> for ZxPass<'_> {
	type Report = crate::ZxReport;
	type Error = crate::WorkerError;
	fn name(&self) -> &'static str {
		"zx"
	}
	fn run(
		self,
		input: QuantumRegion,
		_ledger: &BudgetLedger,
	) -> std::result::Result<PassOutput<QuantumRegion, crate::ZxReport>, crate::WorkerError> {
		let (value, report) =
			crate::ZxPasses::optimize_zx(input, self.client, self.seed, self.limits)?;
		let claim = PortableScopedClaim::from_scoped(*report.claim())?;
		Ok(PassOutput::new(value, claim, report, None))
	}
}

/// Exact ZX region simplification pass over a `Program<Verified>`.
#[cfg(feature = "workers")]
#[derive(Debug)]
pub struct StructuredZxPass<'a> {
	pub client: &'a crate::optimizer::Client,
	pub seed: u64,
	pub limits: quest_math::Limits,
}
#[cfg(feature = "workers")]
impl sealed::SealedPass<Program<Verified>> for StructuredZxPass<'_> {}
#[cfg(feature = "workers")]
impl PortablePass<Program<Verified>> for StructuredZxPass<'_> {
	type Report = crate::StructuredZxReport;
	type Error = crate::StructuredWorkerError;
	fn name(&self) -> &'static str {
		"structured_zx"
	}
	fn run(
		self,
		input: Program<Verified>,
		_ledger: &BudgetLedger,
	) -> std::result::Result<
		PassOutput<Program<Verified>, crate::StructuredZxReport>,
		crate::StructuredWorkerError,
	> {
		let (value, report) = input.optimize_zx(self.client, self.seed, self.limits)?;
		let claim = PortableScopedClaim::from_scoped(*report.claim())?;
		Ok(PassOutput::new(value, claim, report, None))
	}
}

/// Exact meet-in-the-middle region pass over a `QuantumRegion`.
#[cfg(feature = "workers")]
#[derive(Debug)]
pub struct ExactMitmPass<'a> {
	pub start_offset: usize,
	pub client: &'a crate::optimizer::Client,
	pub seed: u64,
	pub search_limits: quest_optimizer_protocol::MitmLimits,
	pub proof_limits: quest_math::Limits,
	pub max_output: usize,
}
#[cfg(feature = "workers")]
impl sealed::SealedPass<QuantumRegion> for ExactMitmPass<'_> {}
#[cfg(feature = "workers")]
impl PortablePass<QuantumRegion> for ExactMitmPass<'_> {
	type Report = crate::ExactMitmReport;
	type Error = crate::WorkerError;
	fn name(&self) -> &'static str {
		"exact_mitm"
	}
	fn run(
		self,
		input: QuantumRegion,
		_ledger: &BudgetLedger,
	) -> std::result::Result<PassOutput<QuantumRegion, crate::ExactMitmReport>, crate::WorkerError>
	{
		let (value, report) = crate::MeetInTheMiddlePasses::exact_mitm_candidate_from(
			input,
			self.start_offset,
			self.client,
			self.seed,
			self.search_limits,
			self.proof_limits,
			self.max_output,
		)?;
		let claim = PortableScopedClaim::from_scoped(*report.claim())?;
		Ok(PassOutput::new(value, claim, report, None))
	}
}

/// Approximate meet-in-the-middle rotation pass over a `QuantumRegion`.
#[cfg(feature = "workers")]
#[derive(Debug)]
pub struct ApproxMitmPass<'a> {
	pub start_offset: usize,
	pub client: &'a crate::optimizer::Client,
	pub epsilon_bits: u64,
	pub seed: u64,
	pub search_limits: quest_optimizer_protocol::MitmLimits,
	pub proof_limits: quest_math::Limits,
	pub max_output: usize,
}
#[cfg(feature = "workers")]
impl sealed::SealedPass<QuantumRegion> for ApproxMitmPass<'_> {}
#[cfg(feature = "workers")]
impl PortablePass<QuantumRegion> for ApproxMitmPass<'_> {
	type Report = crate::ApproxMitmReport;
	type Error = crate::WorkerError;
	fn name(&self) -> &'static str {
		"approx_mitm"
	}
	fn run(
		self,
		input: QuantumRegion,
		_ledger: &BudgetLedger,
	) -> std::result::Result<PassOutput<QuantumRegion, crate::ApproxMitmReport>, crate::WorkerError>
	{
		let (value, report) = crate::ApproximateBeamPasses::approx_mitm_candidate_from(
			input,
			self.start_offset,
			self.client,
			self.epsilon_bits,
			self.seed,
			self.search_limits,
			self.proof_limits,
			self.max_output,
		)?;
		let claim = PortableScopedClaim::from_scoped(*report.claim())?;
		let error_bound = if matches!(
			report.outcome,
			Some(crate::optimizer::MitmResult::Candidate(_))
		) {
			Some(quest_math::dyadic_from_bits(
				self.epsilon_bits,
				self.proof_limits,
			)?)
		} else {
			None
		};
		Ok(PassOutput::new(value, claim, report, error_bound))
	}
}

// --- Reusable first-class pipelines ---

#[derive(Debug, Clone)]
pub struct PipelineReport {
	claim: PortableScopedClaim,
	steps: Vec<(&'static str, PortableScopedClaim)>,
}

impl PipelineReport {
	#[must_use]
	pub const fn claim(&self) -> &PortableScopedClaim {
		&self.claim
	}
	#[must_use]
	pub fn steps(&self) -> &[(&'static str, PortableScopedClaim)] {
		&self.steps
	}
}

#[derive(Debug, Clone)]
pub enum RegionStep {
	Exact(ExactOptions),
	Linear(LinearOptions),
	Parity(ParityOptions),
	Beam(PortableOptions, BeamOptions),
}

#[derive(Debug, Clone, Default)]
pub struct RegionPipeline {
	steps: Vec<RegionStep>,
}

impl RegionPipeline {
	#[must_use]
	pub const fn new() -> Self {
		Self { steps: Vec::new() }
	}
	#[must_use]
	pub fn then(mut self, step: RegionStep) -> Self {
		self.steps.push(step);
		self
	}
	#[must_use]
	pub fn steps(&self) -> &[RegionStep] {
		&self.steps
	}
	/// Run all steps sequentially, returning the last admitted `Staged<QuantumRegion>`
	/// inside `StageError` on failure.
	/// # Errors
	/// Returns `StageError<QuantumRegion>` if any step fails.
	#[allow(clippy::result_large_err)]
	pub fn run(
		&self,
		mut input: Staged<QuantumRegion>,
		ledger: &BudgetLedger,
	) -> std::result::Result<(Staged<QuantumRegion>, PipelineReport), StageError<QuantumRegion>>
	{
		let mut steps = Vec::new();
		for step in &self.steps {
			let (next, name) = match step {
				RegionStep::Exact(opts) => (input.apply(ExactPass(*opts), ledger)?.0, "exact"),
				RegionStep::Linear(opts) => (input.apply(LinearPass(*opts), ledger)?.0, "linear"),
				RegionStep::Parity(opts) => (input.apply(ParityPass(*opts), ledger)?.0, "parity"),
				RegionStep::Beam(opts, beam) => (
					input
						.apply(PortableBeamPass(opts.clone(), *beam), ledger)?
						.0,
					"portable_beam",
				),
			};
			steps.push((name, *next.claim()));
			input = next;
		}
		let claim = *input.claim();
		Ok((input, PipelineReport { claim, steps }))
	}
}

#[derive(Debug, Clone)]
pub enum StructuredStep {
	Classical(classical::OptimizationLimits),
	Quantum(StructuredQuantumOptions),
	PortableSearch(PortableOptions, BeamOptions),
}

#[derive(Debug, Clone, Default)]
pub struct StructuredPipeline {
	steps: Vec<StructuredStep>,
}

impl StructuredPipeline {
	#[must_use]
	pub const fn new() -> Self {
		Self { steps: Vec::new() }
	}
	#[must_use]
	pub fn then(mut self, step: StructuredStep) -> Self {
		self.steps.push(step);
		self
	}
	#[must_use]
	pub fn steps(&self) -> &[StructuredStep] {
		&self.steps
	}
	/// Run all steps sequentially, returning the last admitted `Staged<Program<Verified>>`
	/// inside `StageError` on failure.
	/// # Errors
	/// Returns `StageError<Program<Verified>>` if any step fails.
	#[allow(clippy::result_large_err, clippy::type_complexity)]
	pub fn run(
		&self,
		mut input: Staged<Program<Verified>>,
		ledger: &BudgetLedger,
	) -> std::result::Result<
		(Staged<Program<Verified>>, PipelineReport),
		StageError<Program<Verified>>,
	> {
		let mut steps = Vec::new();
		for step in &self.steps {
			let (next, name) = match step {
				StructuredStep::Classical(limits) => {
					(input.apply(ClassicalPass(*limits), ledger)?.0, "classical")
				}
				StructuredStep::Quantum(opts) => (
					input.apply(StructuredQuantumPass(*opts), ledger)?.0,
					"structured_quantum",
				),
				StructuredStep::PortableSearch(opts, beam) => (
					input
						.apply(PortableBeamPass(opts.clone(), *beam), ledger)?
						.0,
					"portable_structured_beam",
				),
			};
			steps.push((name, *next.claim()));
			input = next;
		}
		let claim = *input.claim();
		Ok((input, PipelineReport { claim, steps }))
	}
}

// --- Thin 1-for-1 typed ergonomic layer over the Pass Algebra ---

/// Ergonomic portable optimization delegating 1-for-1 to `PortableOptimizer`.
pub trait PortableOptimize: Sized {
	type Value: PortableStage;
	/// # Errors
	/// Rejects admission or verification failure.
	fn optimize_portable(self) -> std::result::Result<PortableOutcome<Self::Value>, CompilerError>;
	/// # Errors
	/// Rejects admission or verification failure.
	fn optimize_portable_with(
		self,
		options: PortableOptions,
		beam: BeamOptions,
	) -> std::result::Result<PortableOutcome<Self::Value>, CompilerError>;
}

impl PortableOptimize for QuantumRegion {
	type Value = Self;
	fn optimize_portable(self) -> std::result::Result<PortableOutcome<Self>, CompilerError> {
		self.optimize_portable_with(PortableOptions::default(), BeamOptions::default())
	}
	fn optimize_portable_with(
		self,
		options: PortableOptions,
		beam: BeamOptions,
	) -> std::result::Result<PortableOutcome<Self>, CompilerError> {
		PortableOptimizer::from_region(self, options)?.search(beam)
	}
}

impl PortableOptimize for BoundRegion {
	type Value = Self;
	fn optimize_portable(self) -> std::result::Result<PortableOutcome<Self>, CompilerError> {
		self.optimize_portable_with(PortableOptions::default(), BeamOptions::default())
	}
	fn optimize_portable_with(
		self,
		options: PortableOptions,
		beam: BeamOptions,
	) -> std::result::Result<PortableOutcome<Self>, CompilerError> {
		PortableOptimizer::from_bound(self, options)?.search(beam)
	}
}

impl PortableOptimize for Program<Verified> {
	type Value = Self;
	fn optimize_portable(self) -> std::result::Result<PortableOutcome<Self>, CompilerError> {
		self.optimize_portable_with(PortableOptions::default(), BeamOptions::default())
	}
	fn optimize_portable_with(
		self,
		options: PortableOptions,
		beam: BeamOptions,
	) -> std::result::Result<PortableOutcome<Self>, CompilerError> {
		PortableOptimizer::from_verified(self, options)?.search(beam)
	}
}

/// Note: `Program<Executable>` lifts back to `Program<Verified>`, so this returns
/// `PortableOutcome<Program<Verified>>` (re-compile with `.into_value().compile()`).
impl PortableOptimize for Program<crate::Executable> {
	type Value = Program<Verified>;
	fn optimize_portable(
		self,
	) -> std::result::Result<PortableOutcome<Program<Verified>>, CompilerError> {
		self.optimize_portable_with(PortableOptions::default(), BeamOptions::default())
	}
	fn optimize_portable_with(
		self,
		options: PortableOptions,
		beam: BeamOptions,
	) -> std::result::Result<PortableOutcome<Program<Verified>>, CompilerError> {
		PortableOptimizer::<Program<Verified>>::from_staged(self.into_staged(), options)?
			.search(beam)
	}
}

/// Lossless lowering extension for `BoundRegion` (defined in `quest-language`).
pub trait BoundRegionExt: Sized {
	/// Lower a finite bound region directly into a strictly target-free `Program<Executable>`.
	/// # Errors
	/// Rejects incompatible operands, SSA verification errors, or resource exhaustion.
	fn into_executable(self) -> std::result::Result<Program<crate::Executable>, LanguageError>;
}

impl BoundRegionExt for BoundRegion {
	fn into_executable(self) -> std::result::Result<Program<crate::Executable>, LanguageError> {
		Program::<crate::Constructed>::from_bound_region(self)?.compile()
	}
}

/// Ergonomic post-bind target optimization delegating 1-for-1 to `TargetOptimizer`.
pub trait TargetOptimize: Sized {
	type Publication;
	/// # Errors
	/// Rejects mismatched deployment, unsupported ops, or exhausted budget.
	fn optimize_for(
		self,
		target: &OptimizationTarget,
	) -> std::result::Result<Self::Publication, CompilerError>;
	/// # Errors
	/// Rejects mismatched deployment, unsupported ops, or exhausted budget.
	fn optimize_for_with(
		self,
		options: TargetOptions,
	) -> std::result::Result<Self::Publication, CompilerError>;
}

impl TargetOptimize for BoundRegion {
	type Publication = TargetRegion;
	fn optimize_for(
		self,
		target: &OptimizationTarget,
	) -> std::result::Result<TargetRegion, CompilerError> {
		self.optimize_for_with(TargetOptions::default_for(target.clone()))
	}
	fn optimize_for_with(
		self,
		options: TargetOptions,
	) -> std::result::Result<TargetRegion, CompilerError> {
		TargetOptimizer::from_bound(self, options)?.optimize()
	}
}

impl TargetOptimize for Program<crate::Executable> {
	type Publication = TargetProgram;
	fn optimize_for(
		self,
		target: &OptimizationTarget,
	) -> std::result::Result<TargetProgram, CompilerError> {
		self.optimize_for_with(TargetOptions::default_for(target.clone()))
	}
	fn optimize_for_with(
		self,
		options: TargetOptions,
	) -> std::result::Result<TargetProgram, CompilerError> {
		TargetOptimizer::from_executable(self, options)?.optimize()
	}
}
