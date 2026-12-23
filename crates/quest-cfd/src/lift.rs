//! The two lifts behind one value: request one, admit it, and lift a case onto a temporal grid.
use crate::{
	CfdError,
	cases::CaseDimensions,
	resources::{
		ResourceEstimate, ResourceRequest, SymbolicEstimate, estimate, estimate_carleman,
		estimate_symbolic,
	},
};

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
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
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
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LiftRequest {
	/// Which lift.
	pub kind: LiftKind,
	/// What it transports: by default a sampled ensemble for KvN, and a point for Carleman.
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
struct Sampling {
	extent: f64,
	cells: usize,
	order: usize,
	width: f64,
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
	/// Rejects a field the lift does not take, naming it; a KvN lift of a point; certification
	/// beside an explicit scale; and malformed or unsupported values.
	pub fn admit(&self) -> Result<AdmittedLift, CfdError> {
		let ensemble = self.ensemble.unwrap_or(match self.kind {
			LiftKind::Kvn => EnsembleKind::Sampled,
			LiftKind::Carleman => EnsembleKind::Point,
		});
		if (self.kind, ensemble) == (LiftKind::Kvn, EnsembleKind::Point) {
			return Err(CfdError::InvalidInput(
				"a KvN lift needs a sampled ensemble, not a point",
			));
		}
		self.takes(ensemble)?;
		if self
			.center
			.as_ref()
			.is_some_and(|center| center.iter().any(|x| !x.is_finite()))
		{
			return Err(CfdError::InvalidInput("center must be finite"));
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

	/// Reject the first given field that the lift of this ensemble does not take.
	fn takes(&self, ensemble: EnsembleKind) -> Result<(), CfdError> {
		let sampled = ensemble == EnsembleKind::Sampled;
		let carleman = self.kind == LiftKind::Carleman;
		match [
			(
				"configuration_extent",
				self.configuration_extent.is_some(),
				sampled,
			),
			(
				"configuration_cells",
				self.configuration_cells.is_some(),
				sampled,
			),
			(
				"configuration_order",
				self.configuration_order.is_some(),
				sampled,
			),
			(
				"regularization_width",
				self.regularization_width.is_some(),
				sampled,
			),
			("carleman_order", self.carleman_order.is_some(), carleman),
			("carleman_scale", self.carleman_scale.is_some(), carleman),
			(
				"certify_carleman",
				self.certify_carleman,
				carleman && !sampled,
			),
		]
		.into_iter()
		.find(|&(_, given, applicable)| given && !applicable)
		{
			Some((parameter, ..)) => Err(CfdError::InapplicableLiftParameter {
				lift: self.kind,
				ensemble,
				parameter,
			}),
			None => Ok(()),
		}
	}

	fn sampling(&self) -> Result<Sampling, CfdError> {
		let sampling = Sampling {
			extent: self.configuration_extent.unwrap_or(1.),
			cells: self.configuration_cells.unwrap_or(2),
			order: self.configuration_order.unwrap_or(1),
			width: self.regularization_width.unwrap_or(1.2),
		};
		if !positive(sampling.extent) {
			return Err(CfdError::InvalidInput(
				"configuration_extent must be finite and positive",
			));
		}
		if !positive(sampling.width) {
			return Err(CfdError::InvalidInput(
				"regularization_width must be finite and positive",
			));
		}
		if sampling.cells == 0 {
			return Err(CfdError::InvalidInput(
				"configuration_cells must be positive",
			));
		}
		if !(1..=MAX_CONFIGURATION_ORDER).contains(&sampling.order) {
			return Err(CfdError::InvalidInput("configuration_order must be 1 or 2"));
		}
		Ok(sampling)
	}

	fn truncation_order(&self) -> Result<usize, CfdError> {
		if self.carleman_scale.is_some_and(|scale| !positive(scale)) {
			return Err(CfdError::InvalidInput(
				"carleman_scale must be finite and positive",
			));
		}
		if self.certify_carleman && self.carleman_scale.is_some() {
			return Err(CfdError::InvalidInput(
				"certify_carleman chooses its own scale, so it conflicts with carleman_scale",
			));
		}
		Some(self.carleman_order.unwrap_or(4))
			.filter(|order| (1..=MAX_CARLEMAN_ORDER).contains(order))
			.ok_or(CfdError::InvalidInput(
				"carleman_order must be from 1 to 64",
			))
	}
}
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
			return Err(CfdError::InvalidInput(
				"an estimate assembles nothing, so certify_carleman does not apply to it",
			));
		}
		let request = |configuration_coefficients_per_axis| ResourceRequest {
			local_velocity_dimension: dimensions.local_velocity,
			constraint_rank: dimensions.constraint_rank,
			configuration_coefficients_per_axis,
			time_elements: allowances.time_elements,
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
					decimal,
					decimal_rejection,
					symbolic: estimate_symbolic(&request)?,
				})
			}
			Plan::Carleman { order, .. } => Ok(LiftEstimate::Carleman {
				order,
				// A Carleman estimate reads no configuration axis.
				representation: estimate_carleman(&request(0), order)?,
			}),
		}
	}
}

/// What an estimate assumes beside the lift: a history's size, ancillas and a memory budget.
#[derive(Clone, Debug, serde::Serialize)]
pub struct EstimateAllowances {
	/// Number of causal time elements.
	pub time_elements: u64,
	/// Number of temporal DG coefficients per time element.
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
		decimal: Option<ResourceEstimate>,
		/// Why there are none.
		decimal_rejection: Option<String>,
		/// The sizes as powers, which are always small enough.
		symbolic: SymbolicEstimate,
	},
	/// Every monomial up to the truncation order.
	Carleman {
		/// The truncation order.
		order: usize,
		/// The sizes, whatever the truncation's accuracy.
		representation: ResourceEstimate,
	},
}
