//! Immutable optimizer admission, budget, and cost contracts.
//! The native score predicts preferences; it is not a wall-clock estimate.

mod budget;
mod claim;
mod cost;
mod projection;
pub use budget::*;
pub use claim::{PassClaim, ScopedClaim};
pub use cost::*;
pub use projection::validate_mandatory_projection;

use crate::{
	BoundRegion, BoundSnapshotId, Error, Operation, ParameterId, Program, QuantumRegion, RBig,
	RegionSnapshotId, Result, Verified,
};
use dashu_base::BitTest;
use dashu_int::IBig;

/// Validated mathematical error bound; its field is private to preserve sign.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApproximationBudget(RBig);
impl ApproximationBudget {
	#[must_use]
	pub const fn value(&self) -> &RBig {
		&self.0
	}
}

#[derive(Debug, Clone, PartialEq, Eq)]
/// Approximation is opt-in and keeps local and required-global claims distinct.
pub enum ApproximationMode {
	Disabled,
	Local(ApproximationBudget),
	Global(ApproximationBudget),
}
impl ApproximationMode {
	/// # Errors
	/// Rejects a nonpositive or invalid exact bound.
	pub fn local(epsilon: RBig) -> Result<Self> {
		validate_epsilon(epsilon).map(|value| Self::Local(ApproximationBudget(value)))
	}
	/// # Errors
	/// Rejects a nonpositive or invalid exact bound.
	pub fn global(epsilon: RBig) -> Result<Self> {
		validate_epsilon(epsilon).map(|value| Self::Global(ApproximationBudget(value)))
	}
}
fn validate_epsilon(epsilon: RBig) -> Result<RBig> {
	if epsilon.numerator() <= &IBig::ZERO
		|| epsilon.numerator().bit_len() > 16_384
		|| epsilon.denominator().bit_len() > 16_384
	{
		return Err(Error::Budget("approximation bound"));
	}
	Ok(epsilon)
}

/// Immutable configuration for one consuming optimizer request.
#[derive(Debug, Clone)]
pub struct OptimizationOptions {
	target: OptimizationTarget,
	limits: OptimizationLimits,
	approximation: ApproximationMode,
}
impl OptimizationOptions {
	/// # Errors
	/// This version is infallible because all constituent fields have already
	/// passed their private constructors; program-specific checks occur at admission.
	pub const fn new(
		target: OptimizationTarget,
		limits: OptimizationLimits,
		approximation: ApproximationMode,
	) -> Result<Self> {
		Ok(Self {
			target,
			limits,
			approximation,
		})
	}
	#[must_use]
	pub const fn target(&self) -> &OptimizationTarget {
		&self.target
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

/// Which consuming admission path supplied this request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OptimizerInputKind {
	Region,
	Bound,
	VerifiedStructured,
}

/// Typed identity of the immutable input publication.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OptimizerSnapshot {
	Region(RegionSnapshotId),
	Bound(BoundSnapshotId),
	Structured(crate::language::ssa::SnapshotId),
}

/// A request's owned, already validated input. Its original source authority is retained.
#[derive(Debug, Clone)]
pub enum OptimizerInput {
	Region {
		source: Box<QuantumRegion>,
		bound: BoundRegion,
	},
	Bound(BoundRegion),
	VerifiedStructured(Program<Verified>),
}
impl OptimizerInput {
	#[must_use]
	pub const fn kind(&self) -> OptimizerInputKind {
		match self {
			Self::Region { .. } => OptimizerInputKind::Region,
			Self::Bound(_) => OptimizerInputKind::Bound,
			Self::VerifiedStructured(_) => OptimizerInputKind::VerifiedStructured,
		}
	}
	/// Original finite binding authority, retained separately from execution.
	#[must_use]
	pub const fn source_snapshot_id(&self) -> Option<RegionSnapshotId> {
		match self {
			Self::Region { source, .. } => Some(source.snapshot_id()),
			Self::Bound(bound) => Some(bound.source_snapshot_id()),
			Self::VerifiedStructured(_) => None,
		}
	}
	/// Identity of the executable, including the bound form of an ideal request.
	#[must_use]
	pub const fn snapshot_id(&self) -> OptimizerSnapshot {
		match self {
			Self::Region { bound, .. } | Self::Bound(bound) => {
				OptimizerSnapshot::Bound(bound.snapshot_id())
			}
			Self::VerifiedStructured(program) => {
				OptimizerSnapshot::Structured(program.ssa().snapshot())
			}
		}
	}
}

/// Why a deterministic request stopped. Timeout never publishes unfinished work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopReason {
	NoSearchConfigured,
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
}

/// Immutable publication of the best fully admitted result.
#[derive(Debug)]
pub struct OptimizationOutcome {
	input: OptimizerInput,
	options: OptimizationOptions,
	budget: BudgetUsage,
	stop_reason: StopReason,
	claim: ScopedClaim,
	search_report: Option<crate::BeamReport>,
	_input_allowance: BudgetLease,
	_search_allowances: Vec<BudgetLease>,
}
impl OptimizationOutcome {
	#[must_use]
	pub const fn input_kind(&self) -> OptimizerInputKind {
		self.input.kind()
	}
	#[must_use]
	pub const fn snapshot_id(&self) -> OptimizerSnapshot {
		self.input.snapshot_id()
	}
	#[must_use]
	pub const fn stop_reason(&self) -> StopReason {
		self.stop_reason
	}
	/// Guarantee for the admitted executable and the returned publication.
	#[must_use]
	pub const fn claim(&self) -> &ScopedClaim {
		&self.claim
	}
	#[must_use]
	pub const fn source_snapshot_id(&self) -> Option<RegionSnapshotId> {
		self.input.source_snapshot_id()
	}
	#[must_use]
	pub const fn search_report(&self) -> Option<&crate::BeamReport> {
		self.search_report.as_ref()
	}
	#[must_use]
	pub const fn budget(&self) -> BudgetUsage {
		self.budget
	}
	#[must_use]
	pub const fn options(&self) -> &OptimizationOptions {
		&self.options
	}
	#[must_use]
	pub fn into_input(self) -> OptimizerInput {
		self.input
	}
}

/// Thin consuming admission. Search stages attach after their independent gates.
#[derive(Debug)]
pub struct Optimizer {
	input: OptimizerInput,
	options: OptimizationOptions,
	ledger: BudgetLedger,
	input_allowance: BudgetLease,
}
impl Optimizer {
	/// Executable snapshot admitted before any search or terminal treatment.
	#[must_use]
	pub const fn snapshot_id(&self) -> OptimizerSnapshot {
		self.input.snapshot_id()
	}

	/// Bind the quantum region without discarding original parameter obligations.
	/// # Errors
	/// Rejects invalid bindings, deployment mismatch, or unsupported global composition.
	pub fn from_region(
		program: QuantumRegion,
		bindings: &[(ParameterId, f64)],
		options: OptimizationOptions,
	) -> Result<Self> {
		let ledger = BudgetLedger::new(options.limits);
		let allowance = reserve_input(
			&ledger,
			InputReservation {
				operations: program.schedule().len(),
				edges: program.dependency_count(),
				provenance_bytes: program.provenance().retained_bytes()?,
				bindings: bindings.len(),
				extra_bytes: program.retained_bytes()?,
				extra_work: program.binding_work_estimate()?,
				copies: 2,
			},
		)?;
		let source = Box::new(program.clone());
		let bound = program.bind(bindings)?;
		Self::admit(
			OptimizerInput::Region { source, bound },
			options,
			ledger,
			allowance,
		)
	}
	/// Admit a bound circuit while retaining its own pass APIs.
	/// # Errors
	/// Rejects deployment mismatch or unsupported global composition.
	pub fn from_bound(program: BoundRegion, options: OptimizationOptions) -> Result<Self> {
		let ledger = BudgetLedger::new(options.limits);
		let allowance = reserve_input(
			&ledger,
			InputReservation {
				operations: program.instructions().len(),
				edges: program.dependencies().len(),
				provenance_bytes: program.provenance().retained_bytes()?,
				bindings: program.binding_storage().len(),
				extra_bytes: program.retained_bytes()?,
				extra_work: 0,
				copies: 1,
			},
		)?;
		Self::admit(OptimizerInput::Bound(program), options, ledger, allowance)
	}
	/// Admit independently verified structured SSA. Its original syntax stays owned.
	/// # Errors
	/// Required-global composition is deferred until structured proof adapters exist.
	pub fn from_verified_structured(
		program: Program<Verified>,
		options: OptimizationOptions,
	) -> Result<Self> {
		let ledger = BudgetLedger::new(options.limits);
		let retained = program
			.retained_bytes()
			.map_err(|_| Error::Budget("structured input storage"))?;
		let allowance = reserve_input(
			&ledger,
			InputReservation {
				operations: 0,
				edges: 0,
				provenance_bytes: 0,
				bindings: 0,
				extra_bytes: retained,
				extra_work: 0,
				copies: 1,
			},
		)?;
		Self::admit(
			OptimizerInput::VerifiedStructured(program),
			options,
			ledger,
			allowance,
		)
	}
	fn admit(
		input: OptimizerInput,
		options: OptimizationOptions,
		ledger: BudgetLedger,
		input_allowance: BudgetLease,
	) -> Result<Self> {
		match &input {
			OptimizerInput::Region { bound: program, .. } | OptimizerInput::Bound(program) => {
				if program.num_qubits() != options.target.deployment().width() {
					return Err(Error::Budget("optimizer target width"));
				}
				if program
					.instructions()
					.iter()
					.any(|instruction| matches!(instruction.operation(), Operation::Channel { .. }))
					&& options.target.deployment().kind() != DeploymentKind::DensityMatrix
				{
					return Err(Error::Unsupported("channel requires density deployment"));
				}
				if matches!(options.approximation, ApproximationMode::Global(_))
					&& program.instructions().iter().any(|instruction| {
						matches!(
							instruction.operation(),
							Operation::Numerical { .. }
								| Operation::Oracle { .. }
								| Operation::Conditional { .. }
								| Operation::Measure { .. }
								| Operation::Reset { .. }
								| Operation::Channel { .. }
						)
					}) {
					return Err(Error::Unsupported("global approximation composition"));
				}
			}
			OptimizerInput::VerifiedStructured(_)
				if matches!(options.approximation, ApproximationMode::Global(_)) =>
			{
				return Err(Error::Unsupported(
					"structured global approximation composition",
				));
			}
			OptimizerInput::VerifiedStructured(program) => {
				let entry = program.ssa().program().entry;
				let width = program
					.ssa()
					.slots()
					.iter()
					.filter(|slot| slot.region == entry)
					.try_fold(0usize, |total, slot| match slot.ty {
						crate::language::ssa::Type::Qubit(count) => total
							.checked_add(count)
							.ok_or(Error::Budget("structured target width")),
						_ => Ok(total),
					})?;
				if width != options.target.deployment().width() {
					return Err(Error::Budget("optimizer target width"));
				}
			}
		}
		Ok(Self {
			input,
			options,
			ledger,
			input_allowance,
		})
	}
	#[must_use]
	pub const fn input_kind(&self) -> OptimizerInputKind {
		self.input.kind()
	}
	#[must_use]
	pub const fn options(&self) -> &OptimizationOptions {
		&self.options
	}
	#[must_use]
	pub const fn ledger(&self) -> &BudgetLedger {
		&self.ledger
	}
	/// Publish the unchanged input while later search stages are unavailable.
	/// This explicit stop reason makes a foundation-only run reviewable.
	#[must_use]
	pub fn finish_without_search(self) -> OptimizationOutcome {
		OptimizationOutcome {
			claim: ScopedClaim::unchanged(self.input.snapshot_id()),
			input: self.input,
			options: self.options,
			budget: self.ledger.usage(),
			stop_reason: StopReason::NoSearchConfigured,
			search_report: None,
			_input_allowance: self.input_allowance,
			_search_allowances: Vec::new(),
		}
	}
	/// Run deterministic bounded algebraic search, then publish the best fully admitted result.
	/// # Errors
	/// Rejects invalid search admission before publishing any candidate.
	pub fn search(
		self,
		options: crate::BeamOptions,
	) -> std::result::Result<OptimizationOutcome, crate::CompilerError> {
		let result = crate::beam::run(self.input, &self.options, &self.ledger, options)?;
		Ok(OptimizationOutcome {
			input: result.input,
			options: self.options,
			budget: self.ledger.usage(),
			stop_reason: result.stop_reason,
			claim: *result.report.claim(),
			search_report: Some(result.report),
			_input_allowance: self.input_allowance,
			_search_allowances: result.allowances,
		})
	}
	/// Search with optional parent-certified worker proposals under the shared budget.
	/// # Errors
	/// Rejects invalid worker limits or a failed candidate proof transactionally.
	#[cfg(feature = "workers")]
	pub fn search_with_workers(
		self,
		options: crate::BeamOptions,
		client: &quest_optimizer_client::Client,
		seed: u64,
		limits: quest_math::Limits,
	) -> std::result::Result<OptimizationOutcome, crate::CompilerError> {
		let result = crate::beam::run_with_workers(
			self.input,
			&self.options,
			&self.ledger,
			options,
			client,
			seed,
			limits,
		)?;
		Ok(OptimizationOutcome {
			input: result.input,
			options: self.options,
			budget: self.ledger.usage(),
			stop_reason: result.stop_reason,
			claim: *result.report.claim(),
			search_report: Some(result.report),
			_input_allowance: self.input_allowance,
			_search_allowances: result.allowances,
		})
	}
}

#[derive(Clone, Copy)]
struct InputReservation {
	operations: usize,
	edges: usize,
	provenance_bytes: usize,
	bindings: usize,
	extra_bytes: usize,
	extra_work: u64,
	copies: usize,
}
fn reserve_input(ledger: &BudgetLedger, estimate: InputReservation) -> Result<BudgetLease> {
	let InputReservation {
		operations,
		edges,
		provenance_bytes,
		bindings,
		extra_bytes,
		extra_work,
		copies,
	} = estimate;
	let per_operation = std::mem::size_of::<crate::Instruction>()
		.checked_add(std::mem::size_of::<
			quest_language::quantum::model::Occurrence,
		>())
		.and_then(|n| n.checked_add(std::mem::size_of::<[usize; 8]>()))
		.ok_or(Error::Budget("optimizer input storage"))?;
	let per_edge = std::mem::size_of::<crate::DependencyEdge>()
		.checked_mul(4)
		.ok_or(Error::Budget("optimizer input storage"))?;
	let bytes = operations
		.checked_mul(per_operation)
		.and_then(|n| n.checked_add(edges.checked_mul(per_edge)?))
		.and_then(|n| n.checked_add(provenance_bytes))
		.and_then(|n| n.checked_add(extra_bytes))
		.and_then(|n| {
			n.checked_add(bindings.checked_mul(std::mem::size_of::<(ParameterId, f64)>())?)
		})
		.and_then(|n| n.checked_mul(copies))
		.and_then(|n| n.checked_add(128))
		.and_then(|n| n.checked_add(crate::beam::SELECTED_STEP_BYTES))
		.ok_or(Error::Budget("optimizer input storage"))?;
	let work = operations
		.checked_mul(8)
		.and_then(|n| n.checked_add(edges.checked_mul(2)?))
		.and_then(|n| n.checked_add(bindings.checked_mul(2)?))
		.and_then(|n| n.checked_add(extra_bytes.div_ceil(64)))
		.and_then(|n| n.checked_add(1))
		.ok_or(Error::Budget("optimizer binding work"))?;
	let work = u64::try_from(work)
		.map_err(|_| Error::Budget("optimizer binding work"))?
		.checked_add(extra_work)
		.ok_or(Error::Budget("optimizer binding work"))?;
	ledger.reserve(
		BudgetCategory::Provenance,
		work,
		u64::try_from(bytes).map_err(|_| Error::Budget("optimizer input storage"))?,
	)
}
