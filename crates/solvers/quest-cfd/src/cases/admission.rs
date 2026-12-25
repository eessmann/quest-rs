//! Each case's parameter table: what it takes, its defaults, and what it rejects.
use super::{BenchmarkContract, Case, CaseId, ReferenceRequest};
use crate::{
	CfdError, cases::kdv::KdvMode, geometry::box_geometry::BoxGeometry,
	geometry::cylinder::CylinderMesh, geometry::simplex::BoxBoundary, invalid_parameter,
};

const REYNOLDS: u32 = 100;
const TOO_MANY: &str = "is too large to count the coefficients";

/// A case by name, with any parameters it takes; a missing one takes the case's default.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize)]
pub struct CaseRequest {
	/// The case.
	pub id: CaseId,
	/// Physical polynomial order; every case has one.
	pub order: Option<usize>,
	/// Reynolds number of a Navier–Stokes case.
	pub reynolds: Option<u32>,
	/// Subdivisions per axis of a Taylor–Green or cavity box.
	pub mesh: Option<u32>,
	/// Cells of a one-dimensional case.
	pub cells: Option<u32>,
	/// Initial amplitude of a one-dimensional case.
	pub amplitude: Option<f64>,
	/// Mesh around the cylinder of a shedding case.
	pub cylinder: Option<CylinderMesh>,
}

/// A checked case: every parameter it takes has a value, and nothing is assembled yet.
#[derive(Clone, Debug)]
pub struct AdmittedCase {
	request: CaseRequest,
	dimensions: CaseDimensions,
	pub(super) plan: Plan,
}

/// The coordinate counts of a case, known without assembling it.
///
/// The model keeps `local_velocity - constraint_rank` independent coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub struct CaseDimensions {
	/// Broken coefficients over every cell.
	pub local_velocity: usize,
	/// Independent algebraic constraints on them; zero in one dimension.
	pub constraint_rank: usize,
}

/// The horizon and slab count of a history that names neither.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize)]
pub struct HistoryDefaults {
	/// Final physical time.
	pub horizon: f64,
	/// Equal causal time slabs.
	pub slabs: usize,
}

/// What assembly needs, with every value already checked.
#[derive(Clone, Debug)]
pub(super) enum Plan {
	Smoke {
		viscosity: f64,
	},
	Burgers {
		cells: u32,
		order: usize,
		amplitude: f64,
	},
	Kdv {
		mode: KdvMode,
		cells: u32,
		order: usize,
		amplitude: f64,
	},
	Box {
		contract: BenchmarkContract,
		reynolds: u32,
		geometry: BoxGeometry,
		order: usize,
	},
	Cylinder {
		contract: BenchmarkContract,
		reynolds: u32,
		mesh: CylinderMesh,
	},
}

impl CaseRequest {
	/// A case at its defaults.
	#[must_use]
	pub const fn new(id: CaseId) -> Self {
		Self {
			id,
			order: None,
			reynolds: None,
			mesh: None,
			cells: None,
			amplitude: None,
			cylinder: None,
		}
	}

	/// Check every parameter against the case's table, before anything is assembled.
	///
	/// # Errors
	/// Rejects a parameter the case does not take, naming it; unsupported orders; Reynolds
	/// numbers outside the benchmark contract; malformed values; and `shedding3d`, whose
	/// boundary dynamics are not implemented.
	pub fn admit(&self) -> Result<AdmittedCase, CfdError> {
		match self.id {
			CaseId::Smoke => self.admit_smoke(),
			CaseId::Burgers => self.admit_burgers(),
			CaseId::Kdv => self.admit_kdv(KdvMode::Nonlinear),
			CaseId::Airy => self.admit_kdv(KdvMode::LinearAiry),
			CaseId::Tgv2d | CaseId::Tgv3d => {
				self.admit_box(std::f64::consts::TAU, BoxBoundary::Periodic)
			}
			CaseId::Cavity2d | CaseId::Cavity3d => {
				self.admit_box(1., BoxBoundary::Cavity { lid_speed: 1. })
			}
			CaseId::Shedding2d => self.admit_cylinder(),
			CaseId::Shedding3d => Err(CfdError::Unsupported(
				"shedding3d requires a Neumann far field and convective outflow; only prescribed velocity and natural traction are implemented".into(),
			)),
		}
	}

	fn admit_smoke(&self) -> Result<AdmittedCase, CfdError> {
		self.takes(&["reynolds"])?;
		let order = self.supported_order(&[1])?;
		let reynolds = self.reynolds.unwrap_or(REYNOLDS);
		if reynolds == 0 {
			return Err(invalid_parameter("reynolds", "must be positive"));
		}
		// The reference square's two triangles, with opposite edges identified.
		let (local_velocity, constraint_rank) =
			BoxGeometry::new(2, 1, 1., BoxBoundary::Periodic)?.chart_dimensions(order)?;
		Ok(AdmittedCase {
			request: Self {
				order: Some(order),
				reynolds: Some(reynolds),
				..Self::new(self.id)
			},
			dimensions: CaseDimensions {
				local_velocity,
				constraint_rank,
			},
			plan: Plan::Smoke {
				viscosity: f64::from(reynolds).recip(),
			},
		})
	}

	fn admit_burgers(&self) -> Result<AdmittedCase, CfdError> {
		self.takes(&["cells", "amplitude"])?;
		let order = self.supported_order(&[1, 2])?;
		let cells = self.cells.unwrap_or(4);
		let amplitude = self.amplitude.unwrap_or(0.01);
		if cells == 0 {
			return Err(invalid_parameter("cells", "must be positive"));
		}
		// The heat potential 1 + amplitude·cos(πx) must stay positive.
		if !(amplitude > -1. && amplitude < 1.) {
			return Err(invalid_parameter("amplitude", "must be inside (-1, 1)"));
		}
		self.admit_line(
			order,
			cells,
			amplitude,
			1,
			Plan::Burgers {
				cells,
				order,
				amplitude,
			},
		)
	}

	fn admit_kdv(&self, mode: KdvMode) -> Result<AdmittedCase, CfdError> {
		self.takes(&["cells", "amplitude"])?;
		let order = self.supported_order(&[2, 3])?;
		let cells = self.cells.unwrap_or(4);
		let amplitude = self.amplitude.unwrap_or(0.05);
		if cells < 2 {
			return Err(invalid_parameter("cells", "must be at least 2"));
		}
		if !amplitude.is_finite() {
			return Err(invalid_parameter("amplitude", "must be finite"));
		}
		self.admit_line(
			order,
			cells,
			amplitude,
			2,
			Plan::Kdv {
				mode,
				cells,
				order,
				amplitude,
			},
		)
	}

	/// A periodic or bounded interval carrying `fields` unconstrained scalar DG fields.
	fn admit_line(
		&self,
		order: usize,
		cells: u32,
		amplitude: f64,
		fields: usize,
		plan: Plan,
	) -> Result<AdmittedCase, CfdError> {
		let local_velocity = usize::try_from(cells)
			.ok()
			.zip(order.checked_add(1))
			.and_then(|(cells, modes)| cells.checked_mul(modes))
			.and_then(|modes| modes.checked_mul(fields))
			.ok_or_else(|| invalid_parameter("cells", TOO_MANY))?;
		Ok(AdmittedCase {
			request: Self {
				order: Some(order),
				cells: Some(cells),
				amplitude: Some(amplitude),
				..Self::new(self.id)
			},
			dimensions: CaseDimensions {
				local_velocity,
				constraint_rank: 0,
			},
			plan,
		})
	}

	fn admit_box(&self, extent: f64, boundary: BoxBoundary) -> Result<AdmittedCase, CfdError> {
		self.takes(&["reynolds", "mesh"])?;
		let order = self.supported_order(&[1, 2])?;
		let mesh = self.mesh.unwrap_or(1);
		let (contract, reynolds) = self.benchmark()?;
		if mesh == 0 {
			return Err(invalid_parameter("mesh", "must be positive"));
		}
		let geometry = BoxGeometry::new(contract.dimension, mesh, extent, boundary)?;
		// The order is supported, so only the subdivisions can be out of range.
		let (local_velocity, constraint_rank) = geometry
			.chart_dimensions(order)
			.map_err(|_| invalid_parameter("mesh", TOO_MANY))?;
		Ok(AdmittedCase {
			request: Self {
				order: Some(order),
				reynolds: Some(reynolds),
				mesh: Some(mesh),
				..Self::new(self.id)
			},
			dimensions: CaseDimensions {
				local_velocity,
				constraint_rank,
			},
			plan: Plan::Box {
				contract,
				reynolds,
				geometry,
				order,
			},
		})
	}

	fn admit_cylinder(&self) -> Result<AdmittedCase, CfdError> {
		self.takes(&["reynolds", "cylinder"])?;
		let order = self.supported_order(&[1])?;
		let (contract, reynolds) = self.benchmark()?;
		let mesh = self.cylinder.unwrap_or_default();
		let (local_velocity, constraint_rank) = mesh.chart_dimensions()?;
		Ok(AdmittedCase {
			request: Self {
				order: Some(order),
				reynolds: Some(reynolds),
				cylinder: Some(mesh),
				..Self::new(self.id)
			},
			dimensions: CaseDimensions {
				local_velocity,
				constraint_rank,
			},
			plan: Plan::Cylinder {
				contract,
				reynolds,
				mesh,
			},
		})
	}

	/// Reject the first given parameter outside `applicable`; every case takes an order.
	fn takes(&self, applicable: &[&str]) -> Result<(), CfdError> {
		let given = [
			("reynolds", self.reynolds.is_some()),
			("mesh", self.mesh.is_some()),
			("cells", self.cells.is_some()),
			("amplitude", self.amplitude.is_some()),
			("cylinder", self.cylinder.is_some()),
		];
		match given
			.into_iter()
			.find(|(name, given)| *given && !applicable.contains(name))
		{
			Some((parameter, _)) => Err(CfdError::InapplicableParameter {
				case: self.id,
				parameter,
			}),
			None => Ok(()),
		}
	}

	/// The requested order, or the first supported one.
	fn supported_order(&self, supported: &[usize]) -> Result<usize, CfdError> {
		self.order
			.or_else(|| supported.first().copied())
			.filter(|order| supported.contains(order))
			.ok_or_else(|| {
				invalid_parameter(
					"order",
					format!("must be one of {supported:?} for case {}", self.id),
				)
			})
	}

	/// The family's contract and a Reynolds number it freezes.
	fn benchmark(&self) -> Result<(BenchmarkContract, u32), CfdError> {
		let contract = BenchmarkContract::of(self.id)?;
		let reynolds = self.reynolds.unwrap_or(REYNOLDS);
		contract.viscosity(reynolds)?;
		Ok((contract, reynolds))
	}
}

impl AdmittedCase {
	/// The request with every parameter the case takes filled in, and every other one absent.
	#[must_use]
	pub const fn request(&self) -> &CaseRequest {
		&self.request
	}

	/// Coordinate counts of the model that [`Self::assemble`] builds.
	#[must_use]
	pub const fn dimensions(&self) -> CaseDimensions {
		self.dimensions
	}

	/// Physical polynomial order.
	#[must_use]
	pub const fn order(&self) -> usize {
		match self.plan {
			Plan::Smoke { .. } | Plan::Cylinder { .. } => 1,
			Plan::Burgers { order, .. } | Plan::Kdv { order, .. } | Plan::Box { order, .. } => {
				order
			}
		}
	}

	/// The simulation interval a benchmark contract freezes, for the families that have one.
	#[must_use]
	pub const fn time_window(&self) -> Option<[f64; 2]> {
		match &self.plan {
			Plan::Box { contract, .. } | Plan::Cylinder { contract, .. } => {
				Some(contract.time_window)
			}
			Plan::Smoke { .. } | Plan::Burgers { .. } | Plan::Kdv { .. } => None,
		}
	}

	/// The step size, step count and work limit of an unqualified classical reference.
	#[must_use]
	pub const fn reference_defaults(&self) -> ReferenceRequest {
		let (dt, steps) = match self.plan {
			Plan::Burgers { .. } | Plan::Kdv { .. } => (0.0001, 1000),
			Plan::Smoke { .. } | Plan::Box { .. } | Plan::Cylinder { .. } => (0.001, 1),
		};
		ReferenceRequest {
			dt,
			steps,
			max_work: ReferenceRequest::DEFAULT_MAX_WORK,
		}
	}

	/// The horizon and slab count of an unqualified history.
	#[must_use]
	pub const fn history_defaults(&self) -> HistoryDefaults {
		match self.plan {
			Plan::Burgers { .. } | Plan::Kdv { .. } => HistoryDefaults {
				horizon: 0.1,
				slabs: 2,
			},
			Plan::Smoke { .. } | Plan::Box { .. } | Plan::Cylinder { .. } => HistoryDefaults {
				horizon: 0.01,
				slabs: 1,
			},
		}
	}

	/// Assemble the physical model and its initial state.
	///
	/// # Errors
	/// Rejects models beyond their assembly budget and failed numerical certificates.
	pub fn assemble(&self) -> Result<Case, CfdError> {
		Case::assemble(self.clone())
	}
}
