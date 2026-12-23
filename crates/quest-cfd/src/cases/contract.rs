//! What each benchmark family freezes in advance, independent of any assembly.
use super::CaseId;
use crate::{CfdError, invalid_parameter};

/// A benchmark family's frozen definition; each Reynolds entry denotes a separate configuration.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BenchmarkContract {
	/// The family.
	pub id: CaseId,
	/// Physical space dimension, either two or three.
	pub dimension: usize,
	/// Explicit nondimensional domain geometry.
	pub geometry: String,
	/// Frozen Reynolds numbers, `U_ref L_ref / nu`.
	pub reynolds: Vec<u32>,
	/// Reference velocity in the stated nondimensional coordinates.
	pub reference_velocity: f64,
	/// Reference length; must not be confused with box extent.
	pub reference_length: f64,
	/// Boundary conditions, including outflow and periodic directions.
	pub boundaries: Vec<String>,
	/// Initial velocity and pressure/gauge convention.
	pub initial_condition: String,
	/// Simulation interval in nondimensional physical time.
	pub time_window: [f64; 2],
	/// Measurement interval, distinct from spin-up.
	pub measurement_window: [f64; 2],
	/// Minimum observed shedding cycles in the measurement window, when required.
	#[serde(default)]
	pub measurement_minimum_cycles: Option<u32>,
	/// Physical observables with their normalization conventions.
	pub observables: Vec<String>,
	/// Source or explicit project-defined benchmark convention.
	pub provenance: String,
}

impl BenchmarkContract {
	/// The checked-in contract of one benchmark family.
	///
	/// # Errors
	/// Rejects a case that is not a benchmark family.
	pub fn of(id: CaseId) -> Result<Self, CfdError> {
		let source = match id {
			CaseId::Tgv2d => include_str!("../../cases/tgv2d.json"),
			CaseId::Tgv3d => include_str!("../../cases/tgv3d.json"),
			CaseId::Cavity2d => include_str!("../../cases/cavity2d.json"),
			CaseId::Cavity3d => include_str!("../../cases/cavity3d.json"),
			CaseId::Shedding2d => include_str!("../../cases/shedding2d.json"),
			CaseId::Shedding3d => include_str!("../../cases/shedding3d.json"),
			CaseId::Smoke | CaseId::Burgers | CaseId::Kdv | CaseId::Airy => {
				return Err(CfdError::Unsupported(format!(
					"{id} is not a benchmark family"
				)));
			}
		};
		let contract: Self = serde_json::from_str(source)
			.map_err(|_| CfdError::Assembly("invalid embedded benchmark contract"))?;
		contract.validate()?;
		Ok(contract)
	}

	/// Validate dimensional and time-window consistency.
	///
	/// # Errors
	/// Rejects malformed geometry-independent physical metadata.
	pub fn validate(&self) -> Result<(), CfdError> {
		if ![2, 3].contains(&self.dimension)
			|| self.reynolds.is_empty()
			|| self.reynolds.contains(&0)
		{
			return Err(CfdError::InvalidInput(
				"invalid case dimension or Reynolds number",
			));
		}
		if !self.reference_velocity.is_finite()
			|| self.reference_velocity <= 0.
			|| !self.reference_length.is_finite()
			|| self.reference_length <= 0.
		{
			return Err(CfdError::InvalidInput("invalid Reynolds reference scales"));
		}
		let [start, end] = self.time_window;
		let [measure_start, measure_end] = self.measurement_window;
		if ![start, end, measure_start, measure_end]
			.iter()
			.all(|x| x.is_finite())
			|| start < 0.
			|| end <= start
			|| measure_start < start
			|| measure_end > end
			|| measure_end <= measure_start
		{
			return Err(CfdError::InvalidInput(
				"invalid simulation or measurement interval",
			));
		}
		if self.geometry.is_empty() || self.boundaries.is_empty() || self.observables.is_empty() {
			return Err(CfdError::InvalidInput("incomplete benchmark contract"));
		}
		Ok(())
	}

	/// Kinematic viscosity with the contract's precise Reynolds convention.
	///
	/// # Errors
	/// Rejects a Reynolds number not frozen for this family or invalid scales.
	#[allow(clippy::arithmetic_side_effects)]
	pub fn viscosity(&self, reynolds: u32) -> Result<f64, CfdError> {
		self.validate()?;
		if !self.reynolds.contains(&reynolds) {
			return Err(invalid_parameter(
				"reynolds",
				format!("must be one of {:?} for this benchmark", self.reynolds),
			));
		}
		let nu = self.reference_velocity * self.reference_length / f64::from(reynolds);
		if !nu.is_finite() || nu <= 0. {
			return Err(CfdError::InvalidInput(
				"invalid viscosity from reference scales",
			));
		}
		Ok(nu)
	}
}
