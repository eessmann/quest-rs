//! The two lifts behind one value: admit one flat request, and lift a case onto a temporal grid.
//!
//! A lift carries a case's nonlinear ODE as a linear system over more coordinates. Its stored and
//! streamed histories are built independently of each other from one request. What it reads out
//! stays one of two variants, because the two lifts read out different things (ADR-0013).
//!
//! ```
//! use quest_cfd::{
//!     cases::{CaseId, CaseRequest, ReferenceRequest},
//!     lift::{LiftKind, LiftLimits, LiftOutcome, LiftReadout, LiftRequest, LiftedError},
//!     temporal_layout::{TemporalGrid, TemporalOrder},
//! };
//!
//! let case = CaseRequest::new(CaseId::Burgers).admit()?.assemble()?;
//! let request = LiftRequest {
//!     carleman_order: Some(2),
//!     ..LiftRequest::new(LiftKind::Carleman)
//! };
//! let grid = TemporalGrid::new(0.01, 1, TemporalOrder::Dg1)?;
//! let LiftOutcome::Lifted(lift) = request.admit()?.lift(&case, &grid, LiftLimits::default())?
//! else {
//!     panic!("Burgers starts in motion");
//! };
//! assert_eq!(lift.dimension(), 44);
//! let reference = lift.lifted_reference(ReferenceRequest {
//!     dt: 0.001,
//!     steps: 10,
//!     max_work: ReferenceRequest::DEFAULT_MAX_WORK,
//! })?;
//! assert!(matches!(
//!     reference.error,
//!     LiftedError::Moments(error) if error.coordinates < 1e-7
//! ));
//! assert!(matches!(
//!     reference.lifted,
//!     LiftReadout::Moments(moments) if !moments.truncation.accuracy_established()
//! ));
//! # Ok::<(), quest_cfd::CfdError>(())
//! ```
#![allow(
	clippy::arithmetic_side_effects,
	reason = "Admitted layouts bound every sum of node blocks; readouts reject nonfinite results"
)]
use crate::{
	CfdError,
	cases::ReferenceRequest,
	coordinate_values::AmplitudeRecipe,
	history::HistorySystem,
	physical_model::{PhysicalModel, admit_work, finished},
	polynomial::{CoefficientEvidence, PolynomialEvidence, ScalingEvidence},
	reference_rk4,
	stream_history::{HistoryRowDynamics, HistoryStreamLimits, TemporalHistoryRecipe},
	temporal_layout::{
		InterpolationWeights, TemporalGrid, TemporalLayout, TemporalNode, TemporalNodeSide,
	},
};
use quest_numerics::{Complex64, SparseLimits};
use std::borrow::Cow;

pub mod carleman;
pub mod ensemble;
pub mod kvn;
mod request;

pub use carleman::{CarlemanDegreeOne, CarlemanLift, MomentReadout, TruncationStatus};
pub use ensemble::{EnsembleReference, InitialEnsemble, SampledEnsemble};
pub use kvn::{EnsembleReadout, KvnLift};
pub use request::{
	AdmittedLift, EnsembleKind, EstimateAllowances, LiftEstimate, LiftKind, LiftLimits,
	LiftRequest, MAX_CARLEMAN_ORDER, MAX_CONFIGURATION_ORDER,
};

use carleman::CarlemanEvidence;
use ensemble::EnsembleEvidence;
use kvn::KvnEvidence;

/// What lifting a case came to.
#[allow(
	clippy::large_enum_variant,
	reason = "one value per lifted case, matched by its caller"
)]
pub enum LiftOutcome<'case> {
	/// A lift, ready for its histories.
	Lifted(Lift<'case>),
	/// The trajectory stays at zero, so no normalized history exists and nothing was built.
	ExactZero(ZeroTrajectory),
}
/// A point at rest under a polynomial ODE with no forcing.
#[derive(Clone, Debug, serde::Serialize)]
pub struct ZeroTrajectory {
	/// Every coordinate that stays zero.
	pub physical_dimension: usize,
	/// How that was decided.
	pub evidence: ZeroEvidence,
}
/// Why a trajectory is exactly zero.
#[derive(Clone, Debug, serde::Serialize)]
pub struct ZeroEvidence {
	/// The point has no norm to scale by, and neither has the forcing.
	pub scaling: ScalingEvidence,
	/// How the polynomial ODE was obtained.
	pub polynomial: PolynomialEvidence,
	/// Bounds on its coefficients up to the horizon.
	pub coefficients: CoefficientEvidence,
}

/// One case, lifted onto one temporal grid.
pub struct Lift<'case> {
	model: &'case dyn PhysicalModel,
	ensemble: InitialEnsemble,
	grid: TemporalGrid,
	layout: TemporalLayout,
	adapter: Adapter<'case>,
	evidence: LiftEvidence,
}
enum Adapter<'case> {
	Kvn(KvnLift<'case>),
	Carleman(Box<CarlemanLift<'case>>),
}
/// The lift behind a [`Lift`], for a caller that needs what only one of them has.
#[derive(Clone, Copy)]
pub enum LiftAdapter<'a> {
	/// Its grid and its kinetic energy.
	Kvn(&'a KvnLift<'a>),
	/// Its layout, its scale and its degree-one observables.
	Carleman(&'a CarlemanLift<'a>),
}

/// How a lift was built.
#[derive(Clone, Debug, serde::Serialize)]
pub struct LiftEvidence {
	/// Which lift.
	pub kind: LiftKind,
	/// The model's complete coordinate count.
	pub physical_dimension: usize,
	/// Lifted coordinates in one node block.
	pub lifted_dimension: usize,
	/// Always true: neither lift reduces the physical model.
	pub all_independent_coordinates_retained: bool,
	/// What it transports.
	pub initial_ensemble: EnsembleEvidence,
	/// How the polynomial ODE was obtained.
	pub polynomial: PolynomialEvidence,
	/// What only this kind of lift has, its initial readout included.
	#[serde(flatten)]
	pub adapter: AdapterEvidence,
}
/// The evidence only one lift has.
#[derive(Clone, Debug, serde::Serialize)]
#[serde(untagged)]
pub enum AdapterEvidence {
	/// The configuration grid and the initial ensemble expectation.
	Kvn(Box<KvnEvidence>),
	/// The truncation, the scale and the initial moment recovery.
	Carleman(Box<CarlemanEvidence>),
}

impl<'case> Lift<'case> {
	fn new(
		model: &'case dyn PhysicalModel,
		grid: &TemporalGrid,
		ensemble: InitialEnsemble,
		polynomial: PolynomialEvidence,
		adapter: Adapter<'case>,
		evidence: AdapterEvidence,
	) -> Result<Self, CfdError> {
		let (kind, lifted_dimension) = match &adapter {
			Adapter::Kvn(lift) => (LiftKind::Kvn, lift.grid().dimension()),
			Adapter::Carleman(lift) => (LiftKind::Carleman, lift.layout().dimension()),
		};
		Ok(Self {
			layout: TemporalLayout::new(grid, lifted_dimension)?,
			evidence: LiftEvidence {
				kind,
				physical_dimension: model.dimension(),
				lifted_dimension,
				all_independent_coordinates_retained: true,
				initial_ensemble: ensemble.evidence(),
				polynomial,
				adapter: evidence,
			},
			model,
			ensemble,
			grid: *grid,
			adapter,
		})
	}
	/// Lifted coordinates in one node block.
	#[must_use]
	pub const fn dimension(&self) -> usize {
		self.layout.configuration_dimension()
	}
	/// The layout that both of its histories have.
	#[must_use]
	pub const fn layout(&self) -> TemporalLayout {
		self.layout
	}
	/// What it transports.
	#[must_use]
	pub const fn ensemble(&self) -> &InitialEnsemble {
		&self.ensemble
	}
	/// How it was built.
	#[must_use]
	pub const fn evidence(&self) -> &LiftEvidence {
		&self.evidence
	}
	/// The lift behind this value.
	#[must_use]
	pub const fn adapter(&self) -> LiftAdapter<'_> {
		match &self.adapter {
			Adapter::Kvn(lift) => LiftAdapter::Kvn(lift),
			Adapter::Carleman(lift) => LiftAdapter::Carleman(lift),
		}
	}
	/// Assemble the stored history, with its own dynamics and its own initial vector.
	/// # Errors
	/// Rejects a stored lift beyond its limits and a history beyond `limits`.
	pub fn stored_history(&self, limits: SparseLimits) -> Result<HistorySystem, CfdError> {
		match &self.adapter {
			Adapter::Kvn(lift) => lift.stored_history(&self.grid, limits),
			Adapter::Carleman(lift) => lift.stored_history(&self.grid, limits),
		}
	}
	/// Generate the history a row at a time. Its initial state is [`initial`](Self::initial).
	/// # Errors
	/// Rejects a history beyond `limits`.
	pub fn streamed_history(
		&self,
		limits: HistoryStreamLimits,
	) -> Result<TemporalHistoryRecipe<'_>, CfdError> {
		let dynamics: &dyn HistoryRowDynamics = match &self.adapter {
			Adapter::Kvn(lift) => lift.streamed(),
			Adapter::Carleman(lift) => lift.streamed(),
		};
		TemporalHistoryRecipe::new(dynamics, &self.grid, limits)
	}
	/// The streamed history's initial state, one amplitude at a time.
	#[must_use]
	pub fn initial(&self) -> &dyn AmplitudeRecipe {
		match &self.adapter {
			Adapter::Kvn(lift) => lift.ensemble().bump(),
			Adapter::Carleman(lift) => lift.initial(),
		}
	}
	/// Read a whole history vector at one time.
	/// # Errors
	/// Rejects a time of another layout, a vector that is not one whole history, and a node block
	/// that is zero or not finite.
	pub fn read(&self, at: ReadoutTime, history: &[Complex64]) -> Result<LiftReadout, CfdError> {
		if at.layout() != self.layout {
			return Err(CfdError::InvalidInput(
				"readout time from another temporal layout",
			));
		}
		self.observe(at.time(), at.side(), &at.state(history)?)
	}
	fn observe(
		&self,
		time: f64,
		side: TemporalNodeSide,
		state: &[Complex64],
	) -> Result<LiftReadout, CfdError> {
		Ok(match &self.adapter {
			Adapter::Kvn(lift) => LiftReadout::Ensemble(lift.read(time, side, state)?),
			Adapter::Carleman(lift) => LiftReadout::Moments(lift.read(time, side, state)?),
		})
	}
	/// Integrate the stored lifted dynamics classically to the horizon, and compare the readout
	/// with the same ensemble's classical reference.
	///
	/// This measures the lift's own error, apart from any temporal discretization or quantum
	/// solve. The work limit admits each of the two integrations.
	/// # Errors
	/// Rejects steps that do not end at the horizon, work beyond the limit, a stored lift beyond
	/// its limits, and numerical failures.
	pub fn lifted_reference(&self, request: ReferenceRequest) -> Result<LiftedReference, CfdError> {
		let horizon = self.grid.horizon();
		let time = request.dt * f64::from(request.steps);
		if !time.is_finite() || (time - horizon).abs() > 1e-12 * horizon {
			return Err(CfdError::InvalidInput(
				"lifted reference steps must end at the lift's horizon",
			));
		}
		let (state, integration_modeled_work) = match &self.adapter {
			Adapter::Kvn(lift) => lift.integrate(request)?,
			Adapter::Carleman(lift) => lift.integrate(request)?,
		};
		let classical = self.ensemble.classical_reference(self.model, request)?;
		let lifted_state: Vec<_> = state.into_iter().map(Complex64::from).collect();
		let lifted = self.observe(horizon, TemporalNodeSide::SlabRight, &lifted_state)?;
		let distance = |coordinates: &[f64]| {
			coordinates
				.iter()
				.zip(&classical.coordinate_means)
				.fold(0_f64, |norm, (a, b)| norm.hypot(a - b))
		};
		let error = match &lifted {
			LiftReadout::Ensemble(readout) => LiftedError::Ensemble(EnsembleError {
				coordinate_means: distance(&readout.coordinate_means),
				mean_energy: (readout.mean_energy - classical.mean_energy).abs(),
			}),
			LiftReadout::Moments(readout) => LiftedError::Moments(MomentError {
				coordinates: distance(&readout.coordinates),
				energy: (readout.energy - classical.energy_of_means).abs(),
			}),
		};
		Ok(LiftedReference {
			method: "classical RK4 of the lift's stored linear system and of its initial ensemble's trajectories; no quantum execution",
			dt: request.dt,
			steps: request.steps,
			integration_modeled_work,
			error,
			lifted,
			classical,
			lifted_state,
		})
	}
}

/// When to read a history: at one of its nodes, or between a slab's nodes.
#[derive(Clone, Copy, Debug)]
pub enum ReadoutTime {
	/// One temporal node's own block.
	Node(TemporalNode),
	/// A slab's node blocks, summed with its nodal basis values.
	Interpolated(InterpolationWeights),
}
impl ReadoutTime {
	const fn layout(&self) -> TemporalLayout {
		match self {
			Self::Node(node) => node.layout(),
			Self::Interpolated(weights) => weights.layout(),
		}
	}
	const fn time(&self) -> f64 {
		match self {
			Self::Node(node) => node.time(),
			Self::Interpolated(weights) => weights.time(),
		}
	}
	const fn side(&self) -> TemporalNodeSide {
		match self {
			Self::Node(node) => node.side(),
			Self::Interpolated(weights) => weights.side(),
		}
	}
	fn state<'a>(&self, history: &'a [Complex64]) -> Result<Cow<'a, [Complex64]>, CfdError> {
		match self {
			Self::Node(node) => node.values(history).map(Cow::Borrowed),
			Self::Interpolated(weights) => {
				let layout = weights.layout();
				let mut state = vec![Complex64::new(0., 0.); layout.configuration_dimension()];
				for (node, weight) in weights.weights().iter().enumerate() {
					let block = layout.node(weights.slab(), node)?.values(history)?;
					for (sum, value) in state.iter_mut().zip(block) {
						*sum += weight * value;
					}
				}
				Ok(Cow::Owned(state))
			}
		}
	}
}

/// What a lift reads out. The two variants never share a field (ADR-0013).
#[derive(Clone, Debug, serde::Serialize)]
#[serde(tag = "readout", rename_all = "lowercase")]
pub enum LiftReadout {
	/// A `KvN` lift's ensemble expectation.
	Ensemble(EnsembleReadout),
	/// A Carleman lift's moment recovery.
	Moments(MomentReadout),
}

/// A lift's own linear system integrated classically, against its ensemble's classical reference.
#[derive(Clone, Debug, serde::Serialize)]
pub struct LiftedReference {
	/// What was integrated, and how.
	pub method: &'static str,
	/// Step size of both integrations.
	pub dt: f64,
	/// RK4 steps of both integrations.
	pub steps: u32,
	/// Modeled work of the lifted integration alone.
	pub integration_modeled_work: usize,
	/// The lift's readout at the horizon.
	pub lifted: LiftReadout,
	/// The same ensemble's trajectories at the horizon.
	pub classical: EnsembleReference,
	/// How far the lift's readout is from the classical reference.
	pub error: LiftedError,
	/// The lifted state at the horizon, for diagnostics.
	#[serde(skip)]
	pub lifted_state: Vec<Complex64>,
}

/// The lift's own error at the horizon. The two variants never share a field (ADR-0013).
#[derive(Clone, Copy, Debug, serde::Serialize)]
#[serde(tag = "readout", rename_all = "lowercase")]
pub enum LiftedError {
	/// A `KvN` lift's error.
	Ensemble(EnsembleError),
	/// A Carleman lift's error.
	Moments(MomentError),
}

/// How far a `KvN` lift's ensemble expectation is from its ensemble's trajectories.
#[derive(Clone, Copy, Debug, serde::Serialize)]
pub struct EnsembleError {
	/// Norm of the difference between the coordinate means.
	pub coordinate_means: f64,
	/// Difference between the mean energies.
	pub mean_energy: f64,
}

/// How far a Carleman lift's moment recovery is from its ensemble's trajectories.
#[derive(Clone, Copy, Debug, serde::Serialize)]
pub struct MomentError {
	/// Norm of the difference between the recovered coordinates and the trajectories' means.
	pub coordinates: f64,
	/// Difference between the recovered coordinates' energy and the energy of those means.
	pub energy: f64,
}

/// Integrate a lift's own linear system by RK4, returning its modeled work too.
fn integrate_lifted(
	initial: Vec<f64>,
	entries: usize,
	request: ReferenceRequest,
	drift: impl FnMut(f64, &[f64]) -> Result<Vec<f64>, CfdError>,
) -> Result<(Vec<f64>, usize), CfdError> {
	// Four drift calls of a multiply-add per entry, and the vector updates between them.
	let work_per_step = entries
		.saturating_add(initial.len().saturating_mul(4))
		.saturating_mul(8);
	let work = admit_work(work_per_step, request.steps, request.max_work)?;
	let scratch_bytes = initial.len().saturating_mul(128);
	let attempt = reference_rk4::integrate(
		initial,
		request.dt,
		request.steps,
		scratch_bytes,
		drift,
		|_, _, _| Ok(()),
	);
	Ok((finished(attempt)?, work))
}
