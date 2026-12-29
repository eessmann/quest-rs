//! Pure-Rust target optimization contracts and strictly terminal target publications.
#[cfg_attr(
	not(test),
	expect(dead_code, reason = "terminal owner awaits the consuming stage switch")
)]
#[path = "target_execution/mod.rs"]
mod execution;
use super::{
	ApproximationMode, BudgetLease, BudgetLedger, BudgetUsage, DeploymentKind, DeploymentSnapshot,
	OptimizationTarget, OptimizerSnapshot, PassClaim, PortableProvenance, ScopedClaim,
	TargetForecast, TargetOptions, TargetSnapshotId, fresh_target_snapshot_id,
};
use crate::{
	BeamOptions, BoundRegion, CompilerError, DependencyEdge, Error, FusedRegion, FusionStatus,
	Instruction, LanguageError, MacroLocation, OracleFragment, Program, ProvenanceGraph,
	QuantumPayload, RegionPlan, Result, SourceMap, StructuredResources, TerminalStatus,
	beam::bound_as_ideal_region,
};
use quest_language::{
	classical::ScalarValue,
	ssa,
	vm::{self, PreparedDispatch},
};
use std::collections::BTreeMap;

/// Why a deterministic optimization request stopped. Timeout and worker crash
/// never publish unfinished work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopReason {
	Complete,
	Exhausted,
	RoundLimit,
	CandidateLimit,
	GeneratorLimit,
	WorkerLimit,
	Unscorable,
	WorkLimit,
	StorageLimit,
	Timeout,
	WorkerFailed,
}

/// Stages skipped during structured target optimization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetSkippedStage {
	WorkerSearch,
	UnknownCommunication,
	StaticCostComparison,
	NoStrictImprovement,
	EffectSequenceChanged,
}

/// Read-only accounting report for one target optimization request.
#[derive(Debug, Clone)]
pub struct TargetOptimizationReport {
	pub(crate) claim: ScopedClaim,
	pub(crate) status: TerminalStatus,
	pub(crate) fusion_status: Option<FusionStatus>,
	pub(crate) fused_windows: usize,
	pub(crate) before_forecast: Option<TargetForecast>,
	pub(crate) after_forecast: Option<TargetForecast>,
	pub(crate) reordered: bool,
	pub(crate) rounds: usize,
	pub(crate) generated: usize,
	pub(crate) admitted: usize,
	pub(crate) skipped: Vec<TargetSkippedStage>,
	pub(crate) beam: Option<crate::BeamReport>,
	#[cfg(feature = "workers")]
	pub(crate) worker_requests: usize,
	#[cfg(feature = "workers")]
	pub(crate) worker_trace: Vec<crate::BeamWorkerTraceEntry>,
	#[cfg(feature = "workers")]
	pub(crate) worker_failures: Vec<String>,
	#[cfg(feature = "workers")]
	pub(crate) worker_declines: usize,
	#[cfg(feature = "workers")]
	pub(crate) exact_regions: Vec<std::sync::Arc<crate::ExactRegionCertificate>>,
	#[cfg(feature = "workers")]
	pub(crate) local_rotations: Vec<std::sync::Arc<crate::RotationCertificate>>,
	#[cfg(feature = "workers")]
	pub(crate) approx_regions: Vec<std::sync::Arc<crate::ApproxRegionCertificate>>,
	#[cfg(feature = "workers")]
	pub(crate) cumulative_error: Option<crate::RBig>,
}

impl TargetOptimizationReport {
	#[must_use]
	pub const fn claim(&self) -> &ScopedClaim {
		&self.claim
	}
	#[must_use]
	pub const fn status(&self) -> TerminalStatus {
		self.status
	}
	#[must_use]
	pub const fn fusion_status(&self) -> Option<FusionStatus> {
		self.fusion_status
	}
	#[must_use]
	pub const fn fused_windows(&self) -> usize {
		self.fused_windows
	}
	#[must_use]
	pub const fn before_forecast(&self) -> Option<&TargetForecast> {
		self.before_forecast.as_ref()
	}
	#[must_use]
	pub const fn after_forecast(&self) -> Option<&TargetForecast> {
		self.after_forecast.as_ref()
	}
	#[must_use]
	pub const fn reordered(&self) -> bool {
		self.reordered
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
	pub fn skipped_stages(&self) -> &[TargetSkippedStage] {
		&self.skipped
	}
	/// Detailed beam search accounting when beam search executed.
	#[must_use]
	pub const fn beam(&self) -> Option<&crate::BeamReport> {
		self.beam.as_ref()
	}
	#[cfg(feature = "workers")]
	#[must_use]
	pub const fn worker_requests(&self) -> usize {
		self.worker_requests
	}
	#[cfg(feature = "workers")]
	#[must_use]
	pub fn worker_trace(&self) -> &[crate::BeamWorkerTraceEntry] {
		&self.worker_trace
	}
	#[cfg(feature = "workers")]
	#[must_use]
	pub fn worker_failures(&self) -> &[String] {
		&self.worker_failures
	}
	#[cfg(feature = "workers")]
	#[must_use]
	pub const fn worker_declines(&self) -> usize {
		self.worker_declines
	}
	#[cfg(feature = "workers")]
	#[must_use]
	pub fn exact_regions(&self) -> &[std::sync::Arc<crate::ExactRegionCertificate>] {
		&self.exact_regions
	}
	#[cfg(feature = "workers")]
	#[must_use]
	pub fn local_rotations(&self) -> &[std::sync::Arc<crate::RotationCertificate>] {
		&self.local_rotations
	}
	#[cfg(feature = "workers")]
	#[must_use]
	pub fn approx_regions(&self) -> &[std::sync::Arc<crate::ApproxRegionCertificate>] {
		&self.approx_regions
	}
	#[cfg(feature = "workers")]
	#[must_use]
	pub const fn cumulative_error(&self) -> Option<&crate::RBig> {
		self.cumulative_error.as_ref()
	}
	#[cfg(feature = "workers")]
	#[must_use]
	pub const fn operator_error_bound(&self) -> Option<&crate::RBig> {
		if matches!(self.claim.kind(), PassClaim::GlobalCertified) {
			self.cumulative_error.as_ref()
		} else {
			None
		}
	}
}

/// Finite target payload retained privately inside `TargetRegion`.
#[derive(Debug)]
enum RegionBody {
	Plan(RegionPlan),
	Fused(FusedRegion),
}

/// Sealed marker payload for finite `TargetRegion`.
#[derive(Debug)]
pub struct RegionTarget {
	body: RegionBody,
}

/// Sealed marker payload for structured `TargetProgram`.
#[derive(Debug)]
pub struct StructuredTarget {
	qubits: usize,
	ssa: ssa::VerifiedProgram,
	captures: std::sync::Arc<[ScalarValue]>,
	payloads: std::sync::Arc<BTreeMap<usize, QuantumPayload>>,
	oracles: std::sync::Arc<BTreeMap<usize, OracleFragment>>,
	sources: SourceMap,
	locations: std::sync::Arc<[MacroLocation]>,
	resources: StructuredResources,
	dispatch: PreparedDispatch,
	fused_windows: usize,
}

/// Read-only borrowed view of a finite `TargetRegion` for runtime preparers.
#[derive(Debug, Clone, Copy)]
pub struct TargetRegionRef<'a> {
	pub deployment: DeploymentSnapshot,
	pub num_qubits: usize,
	pub num_bits: usize,
	pub instructions: &'a [Instruction],
	pub dependencies: &'a [DependencyEdge],
	pub provenance: &'a ProvenanceGraph,
	pub requires_density: bool,
}

/// Read-only borrowed view of a structured `TargetProgram` for runtime preparers.
/// Exposes no `Program<Executable>`, no `syntax::Module`, and no portable export path.
#[derive(Debug, Clone, Copy)]
pub struct TargetPlanRef<'a> {
	pub deployment: DeploymentSnapshot,
	pub num_qubits: usize,
	pub ssa: &'a ssa::VerifiedProgram,
	pub dispatch: &'a PreparedDispatch,
	pub captures: &'a [ScalarValue],
	pub payloads: &'a BTreeMap<usize, QuantumPayload>,
	pub oracles: &'a BTreeMap<usize, OracleFragment>,
	pub sources: &'a SourceMap,
	pub locations: &'a [MacroLocation],
	pub resources: StructuredResources,
	pub fused_windows: usize,
}

/// Strictly terminal consuming target publication (pure Rust; zero `quest-sys` dependency).
///
/// Cannot convert back to `QuantumRegion`, `BoundRegion`, `Program<Verified>`, or
/// `Program<Executable>`, cannot re-enter portable passes, cannot reset its `ScopedClaim`,
/// and cannot be exported as a portable artifact.
#[derive(Debug)]
pub struct TargetPublication<K> {
	snapshot_id: TargetSnapshotId,
	source_snapshot_id: OptimizerSnapshot,
	target: OptimizationTarget,
	claim: ScopedClaim,
	selected_steps: Vec<ScopedClaim>,
	portable_provenance: PortableProvenance,
	report: TargetOptimizationReport,
	stop_reason: StopReason,
	budget: BudgetUsage,
	ledger: BudgetLedger,
	body: K,
	#[allow(dead_code)]
	allowances: Vec<BudgetLease>,
}

pub type TargetRegion = TargetPublication<RegionTarget>;
pub type TargetProgram = TargetPublication<StructuredTarget>;

impl<K> TargetPublication<K> {
	#[must_use]
	pub const fn snapshot_id(&self) -> TargetSnapshotId {
		self.snapshot_id
	}
	#[must_use]
	pub const fn source_snapshot_id(&self) -> OptimizerSnapshot {
		self.source_snapshot_id
	}
	#[must_use]
	pub const fn target(&self) -> &OptimizationTarget {
		&self.target
	}
	#[must_use]
	pub const fn deployment(&self) -> DeploymentSnapshot {
		self.target.deployment()
	}
	#[must_use]
	pub const fn claim(&self) -> &ScopedClaim {
		&self.claim
	}
	#[must_use]
	pub fn selected_steps(&self) -> &[ScopedClaim] {
		&self.selected_steps
	}
	#[must_use]
	pub const fn portable_provenance(&self) -> &PortableProvenance {
		&self.portable_provenance
	}
	#[must_use]
	pub const fn report(&self) -> &TargetOptimizationReport {
		&self.report
	}
	#[must_use]
	pub const fn stop_reason(&self) -> StopReason {
		self.stop_reason
	}
	#[must_use]
	pub const fn budget(&self) -> BudgetUsage {
		self.budget
	}
	/// Read-only handle to the request's budget ledger for ADR 0022 post-drop lease checks.
	#[must_use]
	pub const fn ledger(&self) -> &BudgetLedger {
		&self.ledger
	}
}

impl TargetRegion {
	#[must_use]
	pub const fn num_qubits(&self) -> usize {
		match &self.body.body {
			RegionBody::Plan(plan) => plan.num_qubits(),
			RegionBody::Fused(fused) => fused.num_qubits(),
		}
	}
	#[must_use]
	pub fn instructions(&self) -> &[Instruction] {
		match &self.body.body {
			RegionBody::Plan(plan) => plan.instructions(),
			RegionBody::Fused(fused) => fused.instructions(),
		}
	}
	#[must_use]
	pub fn dependencies(&self) -> &[DependencyEdge] {
		match &self.body.body {
			RegionBody::Plan(plan) => plan.dependencies(),
			RegionBody::Fused(fused) => fused.dependencies(),
		}
	}
	#[must_use]
	pub fn provenance(&self) -> &ProvenanceGraph {
		match &self.body.body {
			RegionBody::Plan(plan) => plan.provenance(),
			RegionBody::Fused(fused) => fused.provenance(),
		}
	}
	#[must_use]
	pub fn requires_density_matrix(&self) -> bool {
		match &self.body.body {
			RegionBody::Plan(plan) => plan.requires_density_matrix(),
			RegionBody::Fused(fused) => fused.requires_density_matrix(),
		}
	}
	#[must_use]
	pub const fn is_fused(&self) -> bool {
		matches!(self.body.body, RegionBody::Fused(_))
	}
	/// Read-only borrowed view for runtime preparers; exposes no `BoundRegion`.
	#[must_use]
	pub fn as_region_ref(&self) -> TargetRegionRef<'_> {
		self.body.view(self.deployment())
	}

	/// Promote a finite `TargetRegion` into a structured `TargetProgram` while
	/// staying strictly terminal (preserving `OptimizationTarget`, `ScopedClaim`,
	/// and `TargetSnapshotId`).
	/// # Errors
	/// Rejects invalid lowering, capture construction, or resource limits.
	pub fn into_target_program(self) -> std::result::Result<TargetProgram, LanguageError> {
		let num_qubits = self.num_qubits();
		let num_bits = match &self.body.body {
			RegionBody::Plan(plan) => plan.num_bits(),
			RegionBody::Fused(fused) => fused.num_bits(),
		};
		let exec = compile_target_instructions(num_qubits, num_bits, self.instructions())?;
		let fused_windows = usize::from(self.is_fused());
		Ok(TargetProgram {
			snapshot_id: self.snapshot_id,
			source_snapshot_id: self.source_snapshot_id,
			target: self.target,
			claim: self.claim,
			selected_steps: self.selected_steps,
			portable_provenance: self.portable_provenance,
			report: self.report,
			stop_reason: self.stop_reason,
			budget: self.budget,
			ledger: self.ledger,
			body: StructuredTarget {
				qubits: exec.qubits,
				ssa: exec.ssa,
				captures: exec.captures,
				payloads: exec.payloads,
				oracles: exec.oracles,
				sources: exec.sources,
				locations: exec.locations,
				resources: exec.resources,
				dispatch: exec.dispatch,
				fused_windows,
			},
			allowances: self.allowances,
		})
	}
}

/// Verified, terminal compiled payload derived from a `FusedRegion` for runtime execution.
/// Exposes no `Program<Executable>`, no `BoundRegion`, and no Artifact export path.
#[doc(hidden)]
pub struct RuntimeFusedProgram {
	pub qubits: usize,
	pub ssa: ssa::VerifiedProgram,
	pub captures: std::sync::Arc<[ScalarValue]>,
	pub payloads: std::sync::Arc<BTreeMap<usize, QuantumPayload>>,
	pub oracles: std::sync::Arc<BTreeMap<usize, OracleFragment>>,
	pub sources: SourceMap,
	pub locations: std::sync::Arc<[MacroLocation]>,
	pub resources: StructuredResources,
	pub dispatch: PreparedDispatch,
}

impl RuntimeFusedProgram {
	/// Build a coherent `RegionPlan` for collective execution if effect-free.
	/// # Errors
	/// Rejects effectful, branching, or input-parameterized fused programs.
	pub fn try_coherent_region_with_limits(
		&self,
		interpreter: vm::InterpreterLimits,
		region: crate::ProgramLimits,
		max_bytes: usize,
	) -> std::result::Result<BoundRegion, LanguageError> {
		crate::structured::coherent_region_from_parts(
			self.qubits,
			&self.ssa,
			&self.captures,
			&self.payloads,
			&self.oracles,
			self.resources,
			interpreter,
			region,
			max_bytes,
		)
	}
}

/// Compile a strictly terminal `FusedRegion` for native runtime preparation without
/// converting back to `BoundRegion` or `Program<Executable>`.
/// # Errors
/// Rejects invalid lowering, capture construction, or resource limits.
#[doc(hidden)]
pub fn __compile_fused_for_runtime(
	fused: &FusedRegion,
) -> std::result::Result<RuntimeFusedProgram, LanguageError> {
	let exec =
		compile_target_instructions(fused.num_qubits(), fused.num_bits(), fused.instructions())?;
	Ok(RuntimeFusedProgram {
		qubits: exec.qubits,
		ssa: exec.ssa,
		captures: exec.captures,
		payloads: exec.payloads,
		oracles: exec.oracles,
		sources: exec.sources,
		locations: exec.locations,
		resources: exec.resources,
		dispatch: exec.dispatch,
	})
}

fn compile_target_instructions(
	num_qubits: usize,
	num_bits: usize,
	instructions: &[Instruction],
) -> std::result::Result<crate::structured::CompiledTargetParts, LanguageError> {
	let mut builder = crate::ProgramBuilder::new()?;
	let mut qubits = Vec::new();
	for q in 0..num_qubits {
		qubits.push(builder.qubit(&format!("q{q}"), 1)?);
	}
	let mut bits = Vec::new();
	for c in 0..num_bits {
		let zero = builder.bitstring::<1>("0")?;
		bits.push(builder.output(&format!("c{c}"), &zero)?);
	}
	builder.append_target_instructions(instructions, &qubits, &bits)?;
	builder
		.finish()?
		.verify_target_internal()?
		.compile_target_internal()
}

impl TargetProgram {
	#[must_use]
	pub const fn num_qubits(&self) -> usize {
		self.body.qubits
	}
	#[must_use]
	pub const fn fused_window_count(&self) -> usize {
		self.body.fused_windows
	}
	#[must_use]
	pub fn requires_density_matrix(&self) -> bool {
		self.body
			.ssa
			.reachable_payloads()
			.iter()
			.filter_map(|id| self.body.payloads.get(id))
			.any(QuantumPayload::requires_density_matrix)
	}
	/// Read-only borrowed view for runtime preparers; exposes no `Program<Executable>`.
	#[must_use]
	pub fn as_target_plan(&self) -> TargetPlanRef<'_> {
		TargetPlanRef {
			deployment: self.deployment(),
			num_qubits: self.body.qubits,
			ssa: &self.body.ssa,
			dispatch: &self.body.dispatch,
			captures: &self.body.captures,
			payloads: &self.body.payloads,
			oracles: &self.body.oracles,
			sources: &self.body.sources,
			locations: &self.body.locations,
			resources: self.body.resources,
			fused_windows: self.body.fused_windows,
		}
	}
	/// Build a coherent `RegionPlan` for collective execution if this target program
	/// has no inputs, branches, measurements, resets, or channels.
	/// # Errors
	/// Rejects effectful, branching, or input-parameterized programs.
	pub fn try_coherent_region_with_limits(
		&self,
		interpreter: vm::InterpreterLimits,
		region: crate::ProgramLimits,
		max_bytes: usize,
	) -> std::result::Result<BoundRegion, LanguageError> {
		crate::structured::coherent_region_from_parts(
			self.body.qubits,
			&self.body.ssa,
			&self.body.captures,
			&self.body.payloads,
			&self.body.oracles,
			self.body.resources,
			interpreter,
			region,
			max_bytes,
		)
	}
}

/// Pure-Rust consuming target optimizer. Explicitly post-bind / post-plan only.
#[derive(Debug)]
pub struct TargetOptimizer<K> {
	input: K,
	options: TargetOptions,
	ledger: BudgetLedger,
	input_allowance: BudgetLease,
}

/// Private admission state for finite target optimization.
#[derive(Debug)]
pub struct RegionOptimizerInput {
	bound: BoundRegion,
	provenance: PortableProvenance,
}

/// Private admission state for structured target optimization.
#[derive(Debug)]
pub struct StructuredOptimizerInput {
	program: crate::Program<crate::Executable>,
}

impl TargetOptimizer<RegionOptimizerInput> {
	/// Admit a post-bind `BoundRegion` for target optimization.
	/// Rejects width mismatch, channel-on-state-vector (recursively through nested
	/// `Conditional`s), and unsupported global approximation composition before allocation.
	/// # Errors
	/// Rejects invalid target deployment, unsupported ops, or exhausted budget.
	pub fn from_bound(bound: BoundRegion, options: TargetOptions) -> Result<Self> {
		Self::from_staged(crate::Staged::new(bound), options)
	}

	/// Admit a `Staged<BoundRegion>` preserving prior portable claim lineage.
	/// # Errors
	/// Rejects invalid target deployment, unsupported ops, or exhausted budget.
	pub fn from_staged(staged: crate::Staged<BoundRegion>, options: TargetOptions) -> Result<Self> {
		validate_bound_target(staged.value(), &options)?;
		let ledger = BudgetLedger::new(options.limits());
		let input_allowance = ledger.admit_bound(staged.value(), 0)?;
		let (bound, provenance) = staged.into_parts();
		Ok(Self {
			input: RegionOptimizerInput { bound, provenance },
			options,
			ledger,
			input_allowance,
		})
	}

	#[must_use]
	pub const fn options(&self) -> &TargetOptions {
		&self.options
	}
	#[must_use]
	pub const fn ledger(&self) -> &BudgetLedger {
		&self.ledger
	}

	/// Run target-directed terminal optimization without beam expansion.
	/// # Errors
	/// Rejects invalid admission or unrecoverable compiler failures.
	pub fn optimize(self) -> std::result::Result<TargetRegion, CompilerError> {
		let Self {
			input: RegionOptimizerInput { bound, provenance },
			options,
			ledger,
			input_allowance,
		} = self;
		let source_snapshot = OptimizerSnapshot::Bound(bound.snapshot_id());
		let base_claim = provenance.claim().into_scoped_claim();
		let target_id = fresh_target_snapshot_id()?;
		let (body, report, stop_reason, allowances) = run_bound_terminal(
			bound,
			&options,
			&ledger,
			target_id,
			base_claim,
			input_allowance,
		)?;
		let claim = report.claim;
		let budget = ledger.usage();
		Ok(TargetRegion {
			snapshot_id: target_id,
			source_snapshot_id: source_snapshot,
			target: options.target,
			claim,
			selected_steps: vec![claim],
			portable_provenance: provenance,
			report,
			stop_reason,
			budget,
			ledger,
			body: RegionTarget { body },
			allowances,
		})
	}

	/// Run target-directed bounded beam search followed by terminal fusion if permitted.
	/// # Errors
	/// Rejects invalid search configuration or fatal compiler/proof failures.
	pub fn search(self, beam: BeamOptions) -> std::result::Result<TargetRegion, CompilerError> {
		self.search_inner(
			beam,
			#[cfg(feature = "workers")]
			None,
		)
	}

	#[cfg(feature = "workers")]
	/// Run target-directed bounded beam search with external certified workers.
	/// # Errors
	/// Rejects invalid worker limits or failed candidate proof transactions.
	pub fn search_with_workers(
		self,
		beam: BeamOptions,
		client: &crate::optimizer::Client,
		seed: u64,
		limits: quest_math::Limits,
	) -> std::result::Result<TargetRegion, CompilerError> {
		self.search_inner(beam, Some((client, seed, limits)))
	}

	#[allow(clippy::too_many_lines)]
	fn search_inner(
		self,
		beam: BeamOptions,
		#[cfg(feature = "workers")] worker: Option<(
			&crate::optimizer::Client,
			u64,
			quest_math::Limits,
		)>,
	) -> std::result::Result<TargetRegion, CompilerError> {
		let Self {
			input: RegionOptimizerInput { bound, provenance },
			options,
			ledger,
			input_allowance,
		} = self;
		let source_snapshot = OptimizerSnapshot::Bound(bound.snapshot_id());
		let base_claim = provenance.claim().into_scoped_claim();
		let target_id = fresh_target_snapshot_id()?;
		let run = if let Some(ideal) = bound_as_ideal_region(&bound)? {
			#[cfg(feature = "workers")]
			let res = match worker {
				Some((client, seed, limits)) => crate::beam::run_region_with_workers(
					Box::new(ideal),
					bound.clone(),
					&options,
					&ledger,
					beam,
					client,
					seed,
					limits,
				),
				None => {
					crate::beam::run_region(Box::new(ideal), bound.clone(), &options, &ledger, beam)
				}
			};
			#[cfg(not(feature = "workers"))]
			let res =
				crate::beam::run_region(Box::new(ideal), bound.clone(), &options, &ledger, beam);
			Some(res?)
		} else {
			None
		};
		if let Some(run) = run {
			let body = match run.selected {
				crate::beam::SelectedRegion::Bound(bound) => RegionBody::Plan(bound.plan()?),
				crate::beam::SelectedRegion::Fused(fused) => RegionBody::Fused(fused),
			};
			let final_claim = base_claim.into_terminal(
				OptimizerSnapshot::Target(target_id),
				run.report.claim().kind(),
			);
			let selected_steps = run.report.selected_steps().to_vec();
			let report = TargetOptimizationReport {
				claim: final_claim,
				status: match run.stop_reason {
					StopReason::WorkLimit => TerminalStatus::WorkLimit,
					StopReason::StorageLimit => TerminalStatus::StorageLimit,
					StopReason::Unscorable => TerminalStatus::Unscorable,
					_ => TerminalStatus::Complete,
				},
				fusion_status: run.report.fusion_status(),
				fused_windows: usize::from(matches!(body, RegionBody::Fused(_))),
				before_forecast: run.before_forecast,
				after_forecast: run.after_forecast,
				reordered: run.reordered,
				rounds: run.report.rounds(),
				generated: run.report.generated(),
				admitted: run.report.admitted(),
				skipped: Vec::new(),
				#[cfg(feature = "workers")]
				worker_requests: run.report.worker_requests(),
				#[cfg(feature = "workers")]
				worker_trace: run.report.worker_trace().to_vec(),
				#[cfg(feature = "workers")]
				worker_failures: run.report.worker_failures().to_vec(),
				#[cfg(feature = "workers")]
				worker_declines: run.report.worker_declines(),
				#[cfg(feature = "workers")]
				exact_regions: run.report.exact_regions().to_vec(),
				#[cfg(feature = "workers")]
				local_rotations: run.report.local_rotations().to_vec(),
				#[cfg(feature = "workers")]
				approx_regions: run.report.approx_regions().to_vec(),
				#[cfg(feature = "workers")]
				cumulative_error: run.report.cumulative_error().cloned(),
				beam: Some(run.report),
			};
			// Drop the original input allowance when the beam returned replacement leases.
			let allowances = if run.allowances.is_empty() {
				vec![input_allowance]
			} else {
				drop(input_allowance);
				run.allowances
			};
			let budget = ledger.usage();
			return Ok(TargetRegion {
				snapshot_id: target_id,
				source_snapshot_id: source_snapshot,
				target: options.target,
				claim: final_claim,
				selected_steps,
				portable_provenance: provenance,
				report,
				stop_reason: run.stop_reason,
				budget,
				ledger,
				body: RegionTarget { body },
				allowances,
			});
		}
		let (body, report, stop_reason, allowances) = run_bound_terminal(
			bound,
			&options,
			&ledger,
			target_id,
			base_claim,
			input_allowance,
		)?;
		let claim = report.claim;
		let budget = ledger.usage();
		Ok(TargetRegion {
			snapshot_id: target_id,
			source_snapshot_id: source_snapshot,
			target: options.target,
			claim,
			selected_steps: vec![claim],
			portable_provenance: provenance,
			report,
			stop_reason,
			budget,
			ledger,
			body: RegionTarget { body },
			allowances,
		})
	}
}

impl TargetOptimizer<StructuredOptimizerInput> {
	/// Admit a strictly portable `Program<Executable>` (freshly compiled OR loaded
	/// from a portable artifact) for pure-Rust target optimization.
	/// # Errors
	/// Rejects mismatched deployment width, channel-on-state-vector, structured
	/// global approximation, or exhausted input budget.
	pub fn from_executable(
		program: Program<crate::Executable>,
		options: TargetOptions,
	) -> Result<Self> {
		validate_structured_target(&program, &options)?;
		let ledger = BudgetLedger::new(options.limits());
		let input_allowance = ledger.admit_structured(program.verified_ref(), 0)?;
		Ok(Self {
			input: StructuredOptimizerInput { program },
			options,
			ledger,
			input_allowance,
		})
	}

	#[must_use]
	pub const fn options(&self) -> &TargetOptions {
		&self.options
	}
	#[must_use]
	pub const fn ledger(&self) -> &BudgetLedger {
		&self.ledger
	}

	/// Apply exact cleanup and terminal fusion while preserving the ordered
	/// effects, then rebuild `PreparedDispatch` for the selected program.
	/// # Errors
	/// Rejects unrecoverable verification or admission errors.
	#[allow(clippy::too_many_lines)]
	pub fn optimize(self) -> std::result::Result<TargetProgram, CompilerError> {
		let Self {
			input: StructuredOptimizerInput { program },
			options,
			ledger,
			input_allowance,
		} = self;
		let source_snapshot = OptimizerSnapshot::Structured(program.ssa().snapshot());
		let provenance = program.provenance().clone();
		let base_claim = provenance.claim().into_scoped_claim();
		let target_id = fresh_target_snapshot_id()?;
		let report_lease = match crate::StructuredPipelineReport::reserve(&ledger) {
			Ok(lease) => lease,
			Err(error @ (Error::StorageLimit | Error::WorkLimit)) => {
				let stop_reason = if matches!(error, Error::WorkLimit) {
					StopReason::WorkLimit
				} else {
					StopReason::StorageLimit
				};
				let status = if matches!(error, Error::WorkLimit) {
					TerminalStatus::WorkLimit
				} else {
					TerminalStatus::StorageLimit
				};
				let claim = base_claim
					.into_terminal(OptimizerSnapshot::Target(target_id), PassClaim::Unchanged);
				let (verified, _resources) = program.into_verified_for_target();
				let (exec, _unused_prov) = verified
					.compile_target_parts()
					.map_err(crate::StructuredTerminalError::Language)?;
				let report = TargetOptimizationReport {
					claim,
					status,
					fusion_status: None,
					fused_windows: 0,
					before_forecast: None,
					after_forecast: None,
					reordered: false,
					rounds: 1,
					generated: 0,
					admitted: 0,
					skipped: Vec::new(),
					beam: None,
					#[cfg(feature = "workers")]
					worker_requests: 0,
					#[cfg(feature = "workers")]
					worker_trace: Vec::new(),
					#[cfg(feature = "workers")]
					worker_failures: Vec::new(),
					#[cfg(feature = "workers")]
					worker_declines: 0,
					#[cfg(feature = "workers")]
					exact_regions: Vec::new(),
					#[cfg(feature = "workers")]
					local_rotations: Vec::new(),
					#[cfg(feature = "workers")]
					approx_regions: Vec::new(),
					#[cfg(feature = "workers")]
					cumulative_error: None,
				};
				let budget = ledger.usage();
				return Ok(TargetProgram {
					snapshot_id: target_id,
					source_snapshot_id: source_snapshot,
					target: options.target,
					claim,
					selected_steps: vec![claim],
					portable_provenance: provenance,
					report,
					stop_reason,
					budget,
					ledger,
					body: StructuredTarget {
						qubits: exec.qubits,
						ssa: exec.ssa,
						captures: exec.captures,
						payloads: exec.payloads,
						oracles: exec.oracles,
						sources: exec.sources,
						locations: exec.locations,
						resources: exec.resources,
						dispatch: exec.dispatch,
						fused_windows: 0,
					},
					allowances: vec![input_allowance],
				});
			}
			Err(error) => return Err(error.into()),
		};
		let (verified, _resources) = program.into_verified_for_target();
		let outcome = verified
			.optimize_structured_admitted(&options, &ledger, input_allowance, report_lease)
			.map_err(crate::beam::structured_compiler_error)?;
		let (final_verified, pipe_report, allowances) = outcome.into_parts();
		let (exec, _unused_prov) = final_verified
			.compile_target_parts()
			.map_err(crate::StructuredTerminalError::Language)?;
		let terminal_status = pipe_report.status();
		let fused_windows = pipe_report
			.terminal_report()
			.map_or(0, crate::StructuredTerminalReport::fused_windows);
		let fusion_status = pipe_report
			.terminal_report()
			.and_then(crate::StructuredTerminalReport::fusion_status);
		let claim = base_claim.into_terminal(
			OptimizerSnapshot::Target(target_id),
			pipe_report.claim().kind(),
		);
		let stop_reason = StopReason::from_status(terminal_status);
		let report = TargetOptimizationReport::structured(
			claim,
			terminal_status,
			fusion_status,
			fused_windows,
			pipe_report
				.exact_report()
				.map_or(0, |exact| exact.rewrites.len()),
			pipe_report.skipped_stages(),
		);
		let budget = ledger.usage();
		Ok(TargetProgram {
			snapshot_id: target_id,
			source_snapshot_id: source_snapshot,
			target: options.target,
			claim,
			selected_steps: vec![claim],
			portable_provenance: provenance,
			report,
			stop_reason,
			budget,
			ledger,
			body: StructuredTarget {
				qubits: exec.qubits,
				ssa: exec.ssa,
				captures: exec.captures,
				payloads: exec.payloads,
				oracles: exec.oracles,
				sources: exec.sources,
				locations: exec.locations,
				resources: exec.resources,
				dispatch: exec.dispatch,
				fused_windows,
			},
			allowances,
		})
	}

	/// Alias delegating to [`Self::optimize`] (structured beam worker search is deferred).
	/// # Errors
	/// As for [`Self::optimize`].
	pub fn search(self, _beam: BeamOptions) -> std::result::Result<TargetProgram, CompilerError> {
		self.optimize()
	}
}

impl StopReason {
	const fn from_status(status: TerminalStatus) -> Self {
		match status {
			TerminalStatus::Complete => Self::Complete,
			TerminalStatus::WorkLimit => Self::WorkLimit,
			TerminalStatus::StorageLimit => Self::StorageLimit,
			TerminalStatus::Unscorable => Self::Unscorable,
		}
	}
}

impl TargetOptimizationReport {
	fn structured(
		claim: ScopedClaim,
		status: TerminalStatus,
		fusion_status: Option<FusionStatus>,
		fused_windows: usize,
		admitted: usize,
		skipped: &[TargetSkippedStage],
	) -> Self {
		Self {
			claim,
			status,
			fusion_status,
			fused_windows,
			before_forecast: None,
			after_forecast: None,
			reordered: false,
			rounds: 1,
			generated: 1,
			admitted,
			skipped: skipped.to_vec(),
			beam: None,
			#[cfg(feature = "workers")]
			worker_requests: 0,
			#[cfg(feature = "workers")]
			worker_trace: Vec::new(),
			#[cfg(feature = "workers")]
			worker_failures: Vec::new(),
			#[cfg(feature = "workers")]
			worker_declines: 0,
			#[cfg(feature = "workers")]
			exact_regions: Vec::new(),
			#[cfg(feature = "workers")]
			local_rotations: Vec::new(),
			#[cfg(feature = "workers")]
			approx_regions: Vec::new(),
			#[cfg(feature = "workers")]
			cumulative_error: None,
		}
	}
}

fn validate_bound_target(bound: &BoundRegion, options: &TargetOptions) -> Result<()> {
	if bound.num_qubits() != options.target.deployment().width() {
		return Err(Error::Budget("optimizer target width"));
	}
	if bound
		.instructions()
		.iter()
		.any(|inst| inst.operation().contains_channel())
		&& options.target.deployment().kind() != DeploymentKind::DensityMatrix
	{
		return Err(Error::Unsupported("channel requires density deployment"));
	}
	if matches!(options.approximation, ApproximationMode::Global(_))
		&& bound
			.instructions()
			.iter()
			.any(|inst| inst.operation().contains_non_unitary_or_opaque())
	{
		return Err(Error::Unsupported("global approximation composition"));
	}
	Ok(())
}

fn validate_structured_target(
	program: &Program<crate::Executable>,
	options: &TargetOptions,
) -> Result<()> {
	if matches!(options.approximation, ApproximationMode::Global(_)) {
		return Err(Error::Unsupported(
			"structured global approximation composition",
		));
	}
	if program.num_qubits() != options.target.deployment().width() {
		return Err(Error::Budget("optimizer target width"));
	}
	let reachable_channel = program
		.reachable_quantum_payloads()
		.any(|(_, payload)| payload.requires_density_matrix());
	if reachable_channel && options.target.deployment().kind() != DeploymentKind::DensityMatrix {
		return Err(Error::Unsupported("channel requires density deployment"));
	}
	Ok(())
}

fn run_bound_terminal(
	bound: BoundRegion,
	options: &TargetOptions,
	ledger: &BudgetLedger,
	target_id: TargetSnapshotId,
	base_claim: ScopedClaim,
	input_allowance: BudgetLease,
) -> std::result::Result<
	(
		RegionBody,
		TargetOptimizationReport,
		StopReason,
		Vec<BudgetLease>,
	),
	CompilerError,
> {
	if !matches!(options.target.profile(), crate::CostProfile::NativeV2(_))
		|| matches!(options.approximation, ApproximationMode::Global(_))
	{
		let forecast = options.target.forecast_bound(&bound, ledger)?;
		let claim =
			base_claim.into_terminal(OptimizerSnapshot::Target(target_id), PassClaim::Unchanged);
		let report = TargetOptimizationReport {
			claim,
			status: TerminalStatus::Complete,
			fusion_status: None,
			fused_windows: 0,
			before_forecast: Some(forecast.clone()),
			after_forecast: Some(forecast),
			reordered: false,
			rounds: 1,
			generated: 1,
			admitted: 0,
			skipped: Vec::new(),
			beam: None,
			#[cfg(feature = "workers")]
			worker_requests: 0,
			#[cfg(feature = "workers")]
			worker_trace: Vec::new(),
			#[cfg(feature = "workers")]
			worker_failures: Vec::new(),
			#[cfg(feature = "workers")]
			worker_declines: 0,
			#[cfg(feature = "workers")]
			exact_regions: Vec::new(),
			#[cfg(feature = "workers")]
			local_rotations: Vec::new(),
			#[cfg(feature = "workers")]
			approx_regions: Vec::new(),
			#[cfg(feature = "workers")]
			cumulative_error: None,
		};
		return Ok((
			RegionBody::Plan(bound.plan()?),
			report,
			StopReason::Complete,
			vec![input_allowance],
		));
	}
	let result =
		crate::optimize::TerminalSearch::run(&bound, options.terminal, &options.target, ledger)?;
	let status = result.report.status();
	let fusion_status = Some(result.report.fusion_status());
	let fused_windows = usize::from(result.report.fusions() > 0);
	let before_forecast = result.report.original_cost().cloned();
	let after_forecast = result.report.published_cost().cloned();
	let reordered = result.report.reordered();
	let claim = base_claim.into_terminal(
		OptimizerSnapshot::Target(target_id),
		result.report.claim().kind(),
	);
	let (body, allowances) = match result.winner {
		Some((fused, lease)) => {
			drop(input_allowance);
			(RegionBody::Fused(fused), vec![lease])
		}
		None => (RegionBody::Plan(bound.plan()?), vec![input_allowance]),
	};
	let stop_reason = match status {
		TerminalStatus::Complete => StopReason::Complete,
		TerminalStatus::WorkLimit => StopReason::WorkLimit,
		TerminalStatus::StorageLimit => StopReason::StorageLimit,
		TerminalStatus::Unscorable => StopReason::Unscorable,
	};
	let report = TargetOptimizationReport {
		claim,
		status,
		fusion_status,
		fused_windows,
		before_forecast,
		after_forecast,
		reordered,
		rounds: 1,
		generated: 1,
		admitted: usize::from(matches!(body, RegionBody::Fused(_))),
		skipped: Vec::new(),
		beam: None,
		#[cfg(feature = "workers")]
		worker_requests: 0,
		#[cfg(feature = "workers")]
		worker_trace: Vec::new(),
		#[cfg(feature = "workers")]
		worker_failures: Vec::new(),
		#[cfg(feature = "workers")]
		worker_declines: 0,
		#[cfg(feature = "workers")]
		exact_regions: Vec::new(),
		#[cfg(feature = "workers")]
		local_rotations: Vec::new(),
		#[cfg(feature = "workers")]
		approx_regions: Vec::new(),
		#[cfg(feature = "workers")]
		cumulative_error: None,
	};
	Ok((body, report, stop_reason, allowances))
}

impl RegionTarget {
	fn view(&self, deployment: DeploymentSnapshot) -> TargetRegionRef<'_> {
		let (num_qubits, num_bits, instructions, dependencies, provenance, requires_density) =
			match &self.body {
				RegionBody::Plan(plan) => (
					plan.num_qubits(),
					plan.num_bits(),
					plan.instructions(),
					plan.dependencies(),
					plan.provenance(),
					plan.requires_density_matrix(),
				),
				RegionBody::Fused(fused) => (
					fused.num_qubits(),
					fused.num_bits(),
					fused.instructions(),
					fused.dependencies(),
					fused.provenance(),
					fused.requires_density_matrix(),
				),
			};
		TargetRegionRef {
			deployment,
			num_qubits,
			num_bits,
			instructions,
			dependencies,
			provenance,
			requires_density,
		}
	}
}
