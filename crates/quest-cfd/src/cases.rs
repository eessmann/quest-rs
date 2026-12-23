//! The case catalogue: every named physical problem, admitted once and then assembled.
//!
//! ```
//! use quest_cfd::cases::{CaseId, CaseObservables, CaseRequest};
//!
//! let admitted = CaseRequest::new(CaseId::Burgers).admit()?;
//! let case = admitted.assemble()?;
//! let reference = case.reference(admitted.reference_defaults())?;
//! assert_eq!(reference.independent_dimension, 8);
//! assert!(matches!(
//!     reference.observables,
//!     CaseObservables::Burgers(burgers) if burgers.cole_hopf_l2_error < 1e-3
//! ));
//! # Ok::<(), quest_cfd::CfdError>(())
//! ```
use crate::{
	AssemblyDiagnostics, CfdError, PeriodicBdm1,
	burgers::BurgersDg,
	cylinder::CylinderFlow,
	invalid_parameter,
	kdv::{KdvDg, KdvMode},
	physical_model::{PhysicalModel, admit_work},
	polynomial::PolynomialProduct,
};
use mathcore::multivariate::PolynomialLimits;

mod admission;
mod box_case;
mod contract;
mod reference;

pub use admission::{AdmittedCase, CaseDimensions, CaseRequest, HistoryDefaults};
pub use box_case::{BoxObservables, BoxPressure, VelocityProbe};
pub use contract::BenchmarkContract;
pub use reference::{
	BurgersObservables, CaseObservables, ClassicalReference, KdvObservables, ReferenceRequest,
	SmokeObservables,
};

use admission::Plan;
use box_case::BoxCase;

const BURGERS_VISCOSITY: f64 = 0.1;

/// A named physical problem.
#[derive(
	Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum CaseId {
	/// The five-coordinate periodic two-triangle flow.
	Smoke,
	/// Viscous Burgers on the unit interval.
	Burgers,
	/// Nonlinear `KdV` with its auxiliary field.
	Kdv,
	/// The linear Airy validation problem of the same scheme.
	Airy,
	/// Two-dimensional Taylor–Green vortices.
	Tgv2d,
	/// Three-dimensional Taylor–Green vortices.
	Tgv3d,
	/// The lid-driven square.
	Cavity2d,
	/// The lid-driven cube.
	Cavity3d,
	/// The DFG 2D-2 cylinder in a channel.
	Shedding2d,
	/// The three-dimensional cylinder wake: a contract only, never admitted.
	Shedding3d,
}

impl CaseId {
	/// Every case.
	pub const ALL: [Self; 10] = [
		Self::Smoke,
		Self::Burgers,
		Self::Kdv,
		Self::Airy,
		Self::Tgv2d,
		Self::Tgv3d,
		Self::Cavity2d,
		Self::Cavity3d,
		Self::Shedding2d,
		Self::Shedding3d,
	];

	/// The cases with a benchmark contract.
	pub const BENCHMARK_FAMILIES: [Self; 6] = [
		Self::Tgv2d,
		Self::Tgv3d,
		Self::Cavity2d,
		Self::Cavity3d,
		Self::Shedding2d,
		Self::Shedding3d,
	];

	/// The case's command-line and report name.
	#[must_use]
	pub const fn name(self) -> &'static str {
		match self {
			Self::Smoke => "smoke",
			Self::Burgers => "burgers",
			Self::Kdv => "kdv",
			Self::Airy => "airy",
			Self::Tgv2d => "tgv2d",
			Self::Tgv3d => "tgv3d",
			Self::Cavity2d => "cavity2d",
			Self::Cavity3d => "cavity3d",
			Self::Shedding2d => "shedding2d",
			Self::Shedding3d => "shedding3d",
		}
	}
}

impl std::fmt::Display for CaseId {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.pad(self.name())
	}
}

impl std::str::FromStr for CaseId {
	type Err = CfdError;

	fn from_str(name: &str) -> Result<Self, CfdError> {
		Self::ALL
			.into_iter()
			.find(|id| id.name() == name)
			.ok_or_else(|| CfdError::Unsupported(format!("unknown case {name}")))
	}
}

/// An assembled case: its physical model, its initial state and its observables.
#[derive(Debug)]
pub struct Case {
	admitted: AdmittedCase,
	initial_state: Vec<f64>,
	kind: Kind,
}

/// The concrete model behind each kind of case.
#[derive(Debug)]
enum Kind {
	Smoke(Box<PeriodicBdm1>),
	Burgers {
		model: Box<BurgersDg>,
		amplitude: f64,
	},
	Kdv {
		model: Box<KdvDg>,
		amplitude: f64,
	},
	Box(BoxCase),
	Cylinder(Box<CylinderFlow>),
}

impl Case {
	fn assemble(admitted: AdmittedCase) -> Result<Self, CfdError> {
		let (kind, initial_state) = match &admitted.plan {
			&Plan::Smoke { viscosity } => (
				Kind::Smoke(Box::new(PeriodicBdm1::assemble(viscosity)?)),
				vec![0.15, -0.1, 0.07, 0.11, -0.04],
			),
			&Plan::Burgers {
				cells,
				order,
				amplitude,
			} => {
				let model = BurgersDg::new(cells, order, BURGERS_VISCOSITY)?;
				let initial = model.initial_state(amplitude)?;
				(
					Kind::Burgers {
						model: Box::new(model),
						amplitude,
					},
					initial,
				)
			}
			&Plan::Kdv {
				mode,
				cells,
				order,
				amplitude,
			} => {
				let model = match mode {
					KdvMode::Nonlinear => KdvDg::new(cells, order)?,
					KdvMode::LinearAiry => KdvDg::linear_airy(cells, order)?,
				};
				let initial = model.initial_state(amplitude)?;
				(
					Kind::Kdv {
						model: Box::new(model),
						amplitude,
					},
					initial,
				)
			}
			Plan::Box {
				contract,
				reynolds,
				geometry,
				order,
			} => {
				let (case, initial) = BoxCase::assemble(contract, *reynolds, *geometry, *order)?;
				(Kind::Box(case), initial)
			}
			&Plan::Cylinder { reynolds, mesh, .. } => {
				let flow = CylinderFlow::new(reynolds, mesh)?;
				let initial = flow.initial_state.clone();
				(Kind::Cylinder(Box::new(flow)), initial)
			}
		};
		Ok(Self {
			admitted,
			initial_state,
			kind,
		})
	}

	/// The admission this case was assembled from.
	#[must_use]
	pub const fn admitted(&self) -> &AdmittedCase {
		&self.admitted
	}

	/// The complete physical model.
	#[must_use]
	pub fn model(&self) -> &dyn PhysicalModel {
		match &self.kind {
			Kind::Smoke(model) => model.as_ref(),
			Kind::Burgers { model, .. } => model.as_ref(),
			Kind::Kdv { model, .. } => model.as_ref(),
			Kind::Box(case) => case.model(),
			Kind::Cylinder(flow) => &flow.model,
		}
	}

	/// The case's own initial state, in the model's independent coordinates.
	#[must_use]
	pub fn initial_state(&self) -> &[f64] {
		&self.initial_state
	}

	/// How the model was assembled.
	#[must_use]
	pub fn diagnostics(&self) -> CaseDiagnostics {
		match &self.kind {
			Kind::Smoke(model) => CaseDiagnostics::NavierStokes(model.diagnostics().clone()),
			Kind::Box(case) => CaseDiagnostics::NavierStokes(case.diagnostics().clone()),
			Kind::Cylinder(flow) => CaseDiagnostics::NavierStokes(flow.model.diagnostics().clone()),
			Kind::Burgers { model, .. } => CaseDiagnostics::Burgers {
				physical_dimension: model.dimension(),
				cells: model.cells(),
				viscosity: BURGERS_VISCOSITY,
			},
			Kind::Kdv { model, .. } => CaseDiagnostics::Kdv {
				physical_dimension: model.dimension(),
				auxiliary_dimension: model.field_dimension(),
				cells: model.cells(),
				mode: model.mode(),
				energy_convention: "integral of u squared plus auxiliary field squared",
			},
		}
	}

	/// The model's drift as a polynomial ODE, with how its coefficients were obtained.
	///
	/// # Errors
	/// Rejects models or coefficients beyond `limits` and a failed comparison with the drift.
	pub fn polynomial_ode(&self, limits: PolynomialLimits) -> Result<PolynomialProduct, CfdError> {
		self.model().polynomial_ode(limits)
	}

	/// Integrate the drift from the initial state by classical RK4 and observe the final state.
	///
	/// # Errors
	/// Rejects nonpositive steps, times beyond a benchmark contract's window and work beyond
	/// the request's limit before the first step, then any numerical failure.
	#[allow(
		clippy::arithmetic_side_effects,
		reason = "the product of a step and a count is checked for finiteness and range"
	)]
	pub fn reference(&self, request: ReferenceRequest) -> Result<ClassicalReference, CfdError> {
		let ReferenceRequest {
			dt,
			steps,
			max_work,
		} = request;
		let time = dt * f64::from(steps);
		if !dt.is_finite() || dt <= 0. {
			return Err(invalid_parameter("dt", "must be finite and positive"));
		}
		if steps == 0 {
			return Err(invalid_parameter("steps", "must be positive"));
		}
		if !time.is_finite() {
			return Err(CfdError::InvalidInput("classical reference time overflow"));
		}
		if self
			.admitted
			.time_window()
			.is_some_and(|[_, end]| time > end)
		{
			return Err(CfdError::InvalidInput(
				"reference time exceeds the benchmark contract's window",
			));
		}
		let model = self.model();
		let integration_modeled_work = admit_work(model.work_per_step()?, steps, max_work)?;
		let final_state = model.integrate(&self.initial_state, dt, steps, max_work)?;
		let observables = self.observe(&final_state, time)?;
		Ok(ClassicalReference {
			case: self.admitted.request().id,
			method: format!("classical RK4 of the complete {}", self.equations()),
			physical_order: self.admitted.order(),
			time,
			dt,
			steps,
			independent_dimension: model.dimension(),
			integration_modeled_work,
			integration_work_limit: max_work,
			final_state,
			observables,
		})
	}

	/// The integrated semidiscrete equations, by discretization.
	fn equations(&self) -> String {
		match (&self.kind, self.admitted.order()) {
			(Kind::Burgers { .. }, order) => format!("split nodal DG{order} Burgers ODE"),
			(Kind::Kdv { .. }, order) => format!("doubled-field ultraweak DG{order} ODE"),
			(Kind::Box(_), 2) => "BDM2/P1 DG ODE".into(),
			(Kind::Smoke(_) | Kind::Box(_), _) => "BDM1/P0 DG ODE".into(),
			(Kind::Cylinder(_), _) => {
				"BDM1/P0 DG ODE on an explicitly polygonal cylinder mesh".into()
			}
		}
	}

	fn observe(&self, state: &[f64], time: f64) -> Result<CaseObservables, CfdError> {
		let initial = &self.initial_state;
		Ok(match &self.kind {
			Kind::Smoke(model) => CaseObservables::Smoke(SmokeObservables {
				energy: model.energy(state)?,
				pressure: model.reconstruct_pressure(state)?,
			}),
			Kind::Burgers { model, amplitude } => CaseObservables::Burgers(BurgersObservables {
				cells: model.cells(),
				viscosity: BURGERS_VISCOSITY,
				initial_energy: model.energy(initial)?,
				final_energy: model.energy(state)?,
				cole_hopf_l2_error: model.l2_error(state, time, *amplitude)?,
			}),
			Kind::Kdv { model, amplitude } => CaseObservables::Kdv(KdvObservables {
				cells: model.cells(),
				mode: model.mode(),
				initial_energy: model.energy(initial)?,
				final_energy: model.energy(state)?,
				initial_masses: model.field_masses(initial)?,
				final_masses: model.field_masses(state)?,
				auxiliary_l2_norm: model.auxiliary_norm(state)?,
				airy_l2_error: match model.mode() {
					KdvMode::Nonlinear => None,
					KdvMode::LinearAiry => Some(model.airy_l2_error(state, time, *amplitude)?),
				},
			}),
			Kind::Box(case) => CaseObservables::Box(case.observe(state, time)?),
			Kind::Cylinder(flow) => CaseObservables::Cylinder(flow.snapshot_at(state, time)?),
		})
	}
}

/// How a case's model was assembled.
#[derive(Clone, Debug, serde::Serialize)]
#[serde(untagged)]
pub enum CaseDiagnostics {
	/// Chart size and residuals of an incompressible flow.
	NavierStokes(AssemblyDiagnostics),
	/// The Burgers discretization.
	Burgers {
		/// Complete coordinate count.
		physical_dimension: usize,
		/// Physical DG cells.
		cells: u32,
		/// Kinematic viscosity.
		viscosity: f64,
	},
	/// The doubled-field `KdV` or Airy discretization.
	Kdv {
		/// Complete coordinate count, both fields included.
		physical_dimension: usize,
		/// Coordinates of the auxiliary field alone.
		auxiliary_dimension: usize,
		/// Physical DG cells.
		cells: u32,
		/// The assembled equation.
		mode: KdvMode,
		/// What the model's energy measures.
		energy_convention: &'static str,
	},
}
