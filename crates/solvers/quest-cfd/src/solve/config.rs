//! Backend selection, budgets, timings and report records for history solves.
use crate::CfdError;
use quest_numerics::Complex64;

/// Explicit simulator selection. Native execution requires the `quantum` feature.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SolveBackend {
	#[default]
	ScalarReference,
	QuestCpu,
}

impl SolveBackend {
	/// Every backend.
	pub const ALL: [Self; 2] = [Self::ScalarReference, Self::QuestCpu];

	/// The backend's command-line name.
	#[must_use]
	pub const fn name(self) -> &'static str {
		match self {
			Self::ScalarReference => "scalar-reference",
			Self::QuestCpu => "quest-cpu",
		}
	}
}

impl std::fmt::Display for SolveBackend {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.pad(self.name())
	}
}

impl std::str::FromStr for SolveBackend {
	type Err = CfdError;

	fn from_str(name: &str) -> Result<Self, CfdError> {
		Self::ALL
			.into_iter()
			.find(|backend| backend.name() == name)
			.ok_or_else(|| CfdError::Unsupported(format!("unknown solve backend {name}")))
	}
}

/// Coherent loading and classical simulator initialization carry different costs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RhsPreparation {
	#[default]
	Coherent,
	SimulatorInitialization,
}

impl RhsPreparation {
	/// Every preparation.
	pub const ALL: [Self; 2] = [Self::Coherent, Self::SimulatorInitialization];

	/// The preparation's command-line name.
	#[must_use]
	pub const fn name(self) -> &'static str {
		match self {
			Self::Coherent => "coherent",
			Self::SimulatorInitialization => "simulator-initialization",
		}
	}
}

impl std::fmt::Display for RhsPreparation {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.pad(self.name())
	}
}

impl std::str::FromStr for RhsPreparation {
	type Err = CfdError;

	fn from_str(name: &str) -> Result<Self, CfdError> {
		Self::ALL
			.into_iter()
			.find(|preparation| preparation.name() == name)
			.ok_or_else(|| CfdError::Unsupported(format!("unknown RHS preparation {name}")))
	}
}

/// Independent admission limits and accuracy requirement for a circuit experiment.
#[derive(Clone, Copy, Debug)]
pub struct SolveBudget {
	/// Modeled solver-managed retained data and concurrent stage workspace.
	/// Allocator bookkeeping, loaded libraries and opaque backend scratch are excluded.
	pub max_bytes: usize,
	pub max_degree: usize,
	pub max_state_query_work: u64,
	pub relative_residual: f64,
	pub certify: bool,
	pub rhs_preparation: RhsPreparation,
}
impl Default for SolveBudget {
	fn default() -> Self {
		Self {
			max_bytes: 268_435_456,
			max_degree: 2047,
			max_state_query_work: 1_000_000_000,
			relative_residual: 0.01,
			certify: true,
			rhs_preparation: RhsPreparation::Coherent,
		}
	}
}
/// Wall-clock stages for this execution, not a scalability or speedup claim.
#[derive(Clone, Copy, Debug, Default, serde::Serialize)]
pub struct SolveTimings {
	pub preprocessing_seconds: f64,
	pub synthesis_seconds: f64,
	pub certification_seconds: f64,
	pub rhs_preparation_seconds: f64,
	pub rhs_compilation_seconds: f64,
	pub backend_preparation_seconds: f64,
	pub transfer_seconds: f64,
	pub execution_seconds: f64,
	pub readout_seconds: f64,
}

/// Circuit execution and physical residual evidence. Full CFD validity is separate.
#[derive(Clone, Debug, serde::Serialize)]
pub struct SolveReport {
	pub status: String,
	pub backend: String,
	pub history_dimension: usize,
	pub retained_physical_coordinates: Option<usize>,
	pub qubits: usize,
	pub polynomial_degree: usize,
	pub alpha: f64,
	pub spectral_lower: f64,
	pub spectral_upper: f64,
	pub reciprocal_scale: f64,
	pub approximation_error_bound: f64,
	pub projector_response_bound: Option<f64>,
	pub conversion_roundoff_estimate: f64,
	pub rhs_norm: f64,
	pub rhs_preparation: String,
	pub rhs_preparation_gates: usize,
	pub rhs_preparation_coefficients: usize,
	pub rhs_preparation_error_bound: Option<f64>,
	pub physical_rescaling: f64,
	pub success_probability: f64,
	pub relative_residual: f64,
	pub residual_tolerance: f64,
	pub timings: SolveTimings,
	/// The exact rounded decoded output is used for the physical residual.
	#[serde(skip)]
	pub solution: Vec<Complex64>,
}
