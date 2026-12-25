//! One flat request for either lift, admitted once.
use super::{
	AdapterEvidence, Lift, LiftOutcome, ZeroEvidence, ZeroTrajectory,
	carleman::{CarlemanLift, CarlemanPlan},
	ensemble::{InitialEnsemble, SampledEnsemble},
	kvn::KvnLift,
	value::Adapter,
};
use crate::{
	CfdError,
	cases::{Case, CaseDimensions},
	histories::temporal_layout::TemporalGrid,
	invalid_parameter,
	resources::{
		ResourceEstimate, ResourceRequest, SymbolicEstimate, estimate, estimate_carleman,
		estimate_symbolic,
	},
};
use quest_mathcore::multivariate::PolynomialLimits;
use quest_numerics::SparseLimits;
use std::sync::Arc;

/// Greatest nodal order of the configuration grid under a sampled ensemble.
pub const MAX_CONFIGURATION_ORDER: usize = 2;
/// Greatest monomial degree of a Carleman lift.
pub const MAX_CARLEMAN_ORDER: usize = 64;

/// Which lift carries the case's nonlinear ODE.
#[derive(
	Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum LiftKind {
	/// The ensemble's density as a wavefunction on its configuration grid.
	#[default]
	Kvn,
	/// The normalized monomials of the scaled physical state, up to a truncation order.
	Carleman,
}
impl LiftKind {
	/// Both lifts.
	pub const ALL: [Self; 2] = [Self::Kvn, Self::Carleman];

	/// The lift's command-line and report name.
	#[must_use]
	pub const fn name(self) -> &'static str {
		match self {
			Self::Kvn => "kvn",
			Self::Carleman => "carleman",
		}
	}
}
impl std::fmt::Display for LiftKind {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.pad(self.name())
	}
}
impl std::str::FromStr for LiftKind {
	type Err = CfdError;
	fn from_str(name: &str) -> Result<Self, CfdError> {
		Self::ALL
			.into_iter()
			.find(|kind| kind.name() == name)
			.ok_or_else(|| CfdError::Unsupported(format!("unknown lift {name}")))
	}
}

/// What a lift transports.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum EnsembleKind {
	/// One physical state.
	Point,
	/// A compact bump around a centre, sampled on a configuration grid.
	Sampled,
}
impl EnsembleKind {
	/// Both kinds of initial ensemble.
	pub const ALL: [Self; 2] = [Self::Point, Self::Sampled];

	/// The kind's command-line and report name.
	#[must_use]
	pub const fn name(self) -> &'static str {
		match self {
			Self::Point => "point",
			Self::Sampled => "sampled",
		}
	}
}
impl std::fmt::Display for EnsembleKind {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.pad(self.name())
	}
}
impl std::str::FromStr for EnsembleKind {
	type Err = CfdError;
	fn from_str(name: &str) -> Result<Self, CfdError> {
		Self::ALL
			.into_iter()
			.find(|kind| kind.name() == name)
			.ok_or_else(|| CfdError::Unsupported(format!("unknown initial ensemble {name}")))
	}
}

/// A lift by kind, with any fields it takes; a missing one takes its default.
///
/// The request describes only what to build. [`LiftLimits`] says how much it may use.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct LiftRequest {
	/// Which lift.
	pub kind: LiftKind,
	/// What it transports: by default a sampled ensemble for `KvN`, and a point for Carleman.
	pub ensemble: Option<EnsembleKind>,
	/// The point, or the centre of the sampled ensemble; by default the case's initial state.
	pub center: Option<Vec<f64>>,
	/// Half the width of the sampled ensemble's grid, which is centred on the origin.
	pub configuration_extent: Option<f64>,
	/// Cells on each axis of the sampled ensemble's grid.
	pub configuration_cells: Option<usize>,
	/// Nodal order of the sampled ensemble's grid.
	pub configuration_order: Option<usize>,
	/// Radius of the sampled ensemble's bump on each axis.
	pub regularization_width: Option<f64>,
	/// Truncation order of a Carleman lift.
	pub carleman_order: Option<usize>,
	/// Physical scale of a Carleman lift, in place of the one derived from its ensemble.
	pub carleman_scale: Option<f64>,
	/// Lift a point only with a certified Carleman truncation bound, at the scale it certifies.
	pub certify_carleman: bool,
}

/// A checked lift: every field it takes has a value, and nothing is assembled yet.
#[derive(Clone, Debug)]
pub struct AdmittedLift {
	request: LiftRequest,
	plan: Plan,
}

/// What lifting needs, with every value already checked.
#[derive(Clone, Copy, Debug)]
enum Plan {
	Kvn(Sampling),
	Carleman {
		sampling: Option<Sampling>,
		order: usize,
	},
}

/// How a sampled ensemble samples its bump.
#[derive(Clone, Copy, Debug)]
pub(super) struct Sampling {
	pub extent: f64,
	pub cells: usize,
	pub order: usize,
	pub width: f64,
}

/// At most how much one lift may use, on either of its two sides.
///
/// Its histories have their own limits.
#[derive(Clone, Copy, Debug, serde::Serialize)]
pub struct LiftLimits {
	/// Lifted coordinates: the configuration grid's nodes, or the monomials.
	pub max_dimension: usize,
	/// Entries of the stored lifted dynamics.
	pub max_entries: usize,
	/// Storage of each part, and of the case's polynomial ODE.
	pub max_bytes: usize,
}
impl Default for LiftLimits {
	fn default() -> Self {
		Self {
			max_dimension: 1_048_576,
			max_entries: 4_194_304,
			max_bytes: 268_435_456,
		}
	}
}
impl LiftLimits {
	pub(super) fn sparse(self) -> SparseLimits {
		SparseLimits {
			max_dimension: self.max_dimension,
			max_entries: self.max_entries,
			max_bytes: self.max_bytes,
			..SparseLimits::default()
		}
	}
}

impl LiftRequest {
	/// A lift at its defaults.
	#[must_use]
	pub const fn new(kind: LiftKind) -> Self {
		Self {
			kind,
			ensemble: None,
			center: None,
			configuration_extent: None,
			configuration_cells: None,
			configuration_order: None,
			regularization_width: None,
			carleman_order: None,
			carleman_scale: None,
			certify_carleman: false,
		}
	}

	/// Check every field against the lift and its ensemble, before anything is assembled.
	///
	/// # Errors
	/// Rejects a field the lift does not take, naming it; a `KvN` lift of a point; certification
	/// beside an explicit scale; and malformed or unsupported values.
	pub fn admit(&self) -> Result<AdmittedLift, CfdError> {
		let ensemble = self.ensemble.unwrap_or(match self.kind {
			LiftKind::Kvn => EnsembleKind::Sampled,
			LiftKind::Carleman => EnsembleKind::Point,
		});
		if (self.kind, ensemble) == (LiftKind::Kvn, EnsembleKind::Point) {
			return Err(invalid_parameter(
				"ensemble",
				"must be sampled for a KvN lift",
			));
		}
		self.takes(ensemble)?;
		if self
			.center
			.as_ref()
			.is_some_and(|center| center.iter().any(|x| !x.is_finite()))
		{
			return Err(invalid_parameter("center", "must be finite"));
		}
		let sampling = match ensemble {
			EnsembleKind::Point => None,
			EnsembleKind::Sampled => Some(self.sampling()?),
		};
		let plan = match (self.kind, sampling) {
			(LiftKind::Kvn, Some(sampling)) => Plan::Kvn(sampling),
			_ => Plan::Carleman {
				sampling,
				order: self.truncation_order()?,
			},
		};
		let mut request = Self {
			ensemble: Some(ensemble),
			..self.clone()
		};
		if let Some(sampling) = sampling {
			request.configuration_extent = Some(sampling.extent);
			request.configuration_cells = Some(sampling.cells);
			request.configuration_order = Some(sampling.order);
			request.regularization_width = Some(sampling.width);
		}
		if let Plan::Carleman { order, .. } = plan {
			request.carleman_order = Some(order);
		}
		Ok(AdmittedLift { request, plan })
	}

	/// The names of the fields that this request sets beside its kind.
	pub fn given(&self) -> impl Iterator<Item = &'static str> {
		[
			("ensemble", self.ensemble.is_some()),
			("center", self.center.is_some()),
			("configuration_extent", self.configuration_extent.is_some()),
			("configuration_cells", self.configuration_cells.is_some()),
			("configuration_order", self.configuration_order.is_some()),
			("regularization_width", self.regularization_width.is_some()),
			("carleman_order", self.carleman_order.is_some()),
			("carleman_scale", self.carleman_scale.is_some()),
			("certify_carleman", self.certify_carleman),
		]
		.into_iter()
		.filter_map(|(field, given)| given.then_some(field))
	}

	/// Reject the first given field that the lift of this ensemble does not take.
	fn takes(&self, ensemble: EnsembleKind) -> Result<(), CfdError> {
		let sampled = ensemble == EnsembleKind::Sampled;
		let carleman = self.kind == LiftKind::Carleman;
		let applicable = |field: &str| match field {
			"ensemble" | "center" => true,
			"carleman_order" | "carleman_scale" => carleman,
			"certify_carleman" => carleman && !sampled,
			_ => sampled,
		};
		self.given()
			.find(|field| !applicable(field))
			.map_or(Ok(()), |parameter| {
				Err(CfdError::InapplicableLiftParameter {
					lift: self.kind,
					ensemble,
					parameter,
				})
			})
	}

	fn sampling(&self) -> Result<Sampling, CfdError> {
		let sampling = Sampling {
			extent: self.configuration_extent.unwrap_or(1.),
			cells: self.configuration_cells.unwrap_or(2),
			order: self.configuration_order.unwrap_or(1),
			width: self.regularization_width.unwrap_or(1.2),
		};
		if !positive(sampling.extent) {
			return Err(invalid_parameter("configuration_extent", POSITIVE));
		}
		if !positive(sampling.width) {
			return Err(invalid_parameter("regularization_width", POSITIVE));
		}
		if sampling.cells == 0 {
			return Err(invalid_parameter("configuration_cells", "must be positive"));
		}
		if !(1..=MAX_CONFIGURATION_ORDER).contains(&sampling.order) {
			return Err(invalid_parameter("configuration_order", "must be 1 or 2"));
		}
		Ok(sampling)
	}

	fn truncation_order(&self) -> Result<usize, CfdError> {
		if self.carleman_scale.is_some_and(|scale| !positive(scale)) {
			return Err(invalid_parameter("carleman_scale", POSITIVE));
		}
		if self.certify_carleman && self.carleman_scale.is_some() {
			return Err(invalid_parameter(
				"certify_carleman",
				"chooses its own scale, so it takes no explicit one",
			));
		}
		Some(self.carleman_order.unwrap_or(4))
			.filter(|order| (1..=MAX_CARLEMAN_ORDER).contains(order))
			.ok_or_else(|| invalid_parameter("carleman_order", "must be from 1 to 64"))
	}
}
const POSITIVE: &str = "must be finite and positive";
fn positive(value: f64) -> bool {
	value.is_finite() && value > 0.
}

impl AdmittedLift {
	/// The request with every field that has a fixed default filled in.
	///
	/// A missing centre is the case's initial state, and a missing Carleman scale comes from the
	/// ensemble and the horizon.
	#[must_use]
	pub const fn request(&self) -> &LiftRequest {
		&self.request
	}

	/// The initial ensemble that this lift transports, without lifting the case.
	///
	/// # Errors
	/// Rejects a centre that is not one state of the case, and a sampled ensemble beyond
	/// `limits` or with no sample.
	pub fn initial_ensemble(
		&self,
		case: &Case,
		limits: LiftLimits,
	) -> Result<InitialEnsemble, CfdError> {
		match self.plan {
			Plan::Kvn(sampling)
			| Plan::Carleman {
				sampling: Some(sampling),
				..
			} => self
				.samples(case, sampling, limits)
				.map(InitialEnsemble::Sampled),
			Plan::Carleman { sampling: None, .. } => {
				Ok(InitialEnsemble::Point(self.center(case)?.to_vec()))
			}
		}
	}
	fn center<'a>(&'a self, case: &'a Case) -> Result<&'a [f64], CfdError> {
		Some(
			self.request
				.center
				.as_deref()
				.unwrap_or_else(|| case.initial_state()),
		)
		.filter(|center| center.len() == case.model().dimension())
		.ok_or_else(|| {
			invalid_parameter("center", "must have one value for each physical coordinate")
		})
	}
	fn samples(
		&self,
		case: &Case,
		sampling: Sampling,
		limits: LiftLimits,
	) -> Result<Arc<SampledEnsemble>, CfdError> {
		let center = self.center(case)?.to_vec();
		SampledEnsemble::new(center, sampling, limits.max_dimension).map(Arc::new)
	}

	/// Lift a case's nonlinear ODE, ready for histories on one temporal grid.
	///
	/// The horizon matters even before a history exists: it decides the scale, the coefficient
	/// evidence and the certificate of a Carleman lift.
	///
	/// # Errors
	/// Rejects a centre that is not one state of the case, a lift beyond `limits`, a sampled
	/// ensemble with no sample, and a requested certificate that cannot be admitted.
	pub fn lift<'case>(
		&self,
		case: &'case Case,
		grid: &TemporalGrid,
		limits: LiftLimits,
	) -> Result<LiftOutcome<'case>, CfdError> {
		let model = case.model();
		let ode = || {
			case.polynomial_ode(PolynomialLimits {
				max_bytes: limits.max_bytes,
				..PolynomialLimits::default()
			})
		};
		match self.plan {
			Plan::Kvn(sampling) => {
				let samples = self.samples(case, sampling, limits)?;
				let product = ode()?;
				let (lift, evidence) =
					KvnLift::new(model, Arc::clone(&samples), product.ode, limits)?;
				Lift::new(
					model,
					grid,
					InitialEnsemble::Sampled(samples),
					product.evidence,
					Adapter::Kvn(lift),
					AdapterEvidence::Kvn(Box::new(evidence)),
				)
			}
			Plan::Carleman { order, .. } => {
				let ensemble = self.initial_ensemble(case, limits)?;
				let product = ode()?;
				let horizon = grid.horizon();
				let scaling = ensemble.scaling(&product.ode, horizon)?;
				let coefficients = product.ode.coefficient_evidence(horizon)?;
				if scaling.scale.is_none() && matches!(ensemble, InitialEnsemble::Point(_)) {
					return Ok(LiftOutcome::ExactZero(ZeroTrajectory {
						physical_dimension: model.dimension(),
						evidence: ZeroEvidence {
							scaling,
							polynomial: product.evidence,
							coefficients,
						},
					}));
				}
				let plan = CarlemanPlan {
					order,
					scale: self.request.carleman_scale,
					certify: self.request.certify_carleman,
					horizon,
				};
				let (lift, evidence) = CarlemanLift::new(
					model,
					ensemble.clone(),
					product.ode,
					plan,
					scaling,
					coefficients,
					limits,
				)?;
				Lift::new(
					model,
					grid,
					ensemble,
					product.evidence,
					Adapter::Carleman(Box::new(lift)),
					AdapterEvidence::Carleman(Box::new(evidence)),
				)
			}
		}
		.map(LiftOutcome::Lifted)
	}

	/// The size of this lift's history, from a case's dimensions alone.
	///
	/// # Errors
	/// Rejects a certified truncation, which needs the assembled case, and malformed counts.
	pub fn estimate(
		&self,
		dimensions: CaseDimensions,
		allowances: &EstimateAllowances,
	) -> Result<LiftEstimate, CfdError> {
		if self.request.certify_carleman {
			return Err(invalid_parameter(
				"certify_carleman",
				"needs an assembled case, and an estimate assembles none",
			));
		}
		if allowances.slabs == 0 {
			return Err(invalid_parameter("slabs", "must be positive"));
		}
		if allowances.temporal_coefficients == 0 {
			return Err(invalid_parameter(
				"temporal_coefficients",
				"must be positive",
			));
		}
		let budget = &allowances.statevector_budget_bytes;
		if budget.is_empty() || !budget.bytes().all(|digit| digit.is_ascii_digit()) {
			return Err(invalid_parameter(
				"statevector_budget_bytes",
				"must be a decimal integer",
			));
		}
		let request = |configuration_coefficients_per_axis| ResourceRequest {
			local_velocity_dimension: dimensions.local_velocity,
			constraint_rank: dimensions.constraint_rank,
			configuration_coefficients_per_axis,
			slabs: allowances.slabs,
			temporal_coefficients: allowances.temporal_coefficients,
			auxiliary_qubits: allowances.auxiliary_qubits,
			statevector_budget_bytes: allowances.statevector_budget_bytes.clone(),
		};
		match self.plan {
			Plan::Kvn(sampling) => {
				let configuration_coefficients_per_axis = sampling
					.order
					.checked_add(1)
					.and_then(|nodes| nodes.checked_mul(sampling.cells))
					.and_then(|nodes| u32::try_from(nodes).ok())
					.ok_or(CfdError::InvalidInput("configuration axis overflow"))?;
				let request = request(configuration_coefficients_per_axis);
				let (decimal, decimal_rejection) = match estimate(&request) {
					Ok(estimate) => (Some(estimate), None),
					Err(error) => (None, Some(error.to_string())),
				};
				Ok(LiftEstimate::Kvn {
					configuration_coefficients_per_axis,
					decimal: decimal.map(Box::new),
					decimal_rejection,
					symbolic: Box::new(estimate_symbolic(&request)?),
				})
			}
			Plan::Carleman { order, .. } => Ok(LiftEstimate::Carleman {
				order,
				// A Carleman estimate reads no configuration axis.
				representation: Box::new(estimate_carleman(&request(0), order)?),
			}),
		}
	}
}

/// What an estimate assumes beside the lift: a history's size, ancillas and a memory budget.
#[derive(Clone, Debug, serde::Serialize)]
pub struct EstimateAllowances {
	/// Number of slabs.
	pub slabs: u64,
	/// Number of temporal DG coefficients per slab.
	pub temporal_coefficients: u32,
	/// Encoding and solver ancillas, which no estimate constructs or checks.
	pub auxiliary_qubits: usize,
	/// Exact byte budget for a complex-f64 statevector simulator, as a decimal integer.
	pub statevector_budget_bytes: String,
}

/// How large a lift's history is. Never a constructed encoding, nor evidence of accuracy.
#[derive(Clone, Debug, serde::Serialize)]
#[serde(tag = "lift", rename_all = "lowercase")]
pub enum LiftEstimate {
	/// The complete tensor configuration grid.
	Kvn {
		/// Nodes on each axis of the sampled ensemble's grid.
		configuration_coefficients_per_axis: u32,
		/// The sizes as decimal integers, when they are small enough to write out.
		decimal: Option<Box<ResourceEstimate>>,
		/// Why there are none.
		decimal_rejection: Option<String>,
		/// The sizes as powers, which are always small enough.
		symbolic: Box<SymbolicEstimate>,
	},
	/// Every monomial up to the truncation order.
	Carleman {
		/// The truncation order.
		order: usize,
		/// The sizes, whatever the truncation's accuracy.
		representation: Box<ResourceEstimate>,
	},
}
