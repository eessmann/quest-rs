//! The `KvN` lift: a sampled ensemble's density as a wavefunction on its configuration grid.
#![allow(
	clippy::indexing_slicing,
	clippy::suboptimal_flops,
	reason = "The generator's own dimension bounds its rows and columns"
)]
use super::{LiftLimits, ensemble::SampledEnsemble, value::integrate_lifted};
use crate::{
	CfdError,
	cases::ReferenceRequest,
	cases::physical_model::PhysicalModel,
	configuration_space::configuration::{ConfigurationGrid, ConfigurationObservables},
	histories::history::HistorySystem,
	histories::temporal_layout::{TemporalGrid, TemporalNodeSide},
	lifting::kvn_recipe::{KvnHistoryRecipe, KvnRecipeLimits},
	polynomial::PolynomialOde,
	readout::coordinate_values::AmplitudeRecipe as _,
	readout::probability_observation::KvnKineticEnergy,
};
use quest_numerics::{Complex64, SparseLimits, SparseMatrix};
use std::sync::Arc;

/// The lift that transports a sampled ensemble's density.
///
/// Its stored side samples the model's drift on the grid. Its streamed side evaluates the
/// polynomial ODE instead, and the two share nothing but the ensemble.
pub struct KvnLift<'case> {
	model: &'case dyn PhysicalModel,
	ensemble: Arc<SampledEnsemble>,
	streamed: KvnHistoryRecipe<Arc<ConfigurationGrid>, Arc<PolynomialOde>>,
	limits: LiftLimits,
}
impl<'case> KvnLift<'case> {
	pub(super) fn new(
		model: &'case dyn PhysicalModel,
		ensemble: Arc<SampledEnsemble>,
		ode: Arc<PolynomialOde>,
		limits: LiftLimits,
	) -> Result<(Self, KvnEvidence), CfdError> {
		let recipe_limits = recipe_limits(limits);
		let lift = Self {
			streamed: KvnHistoryRecipe::new(ensemble.shared_grid(), ode, recipe_limits)?,
			model,
			ensemble,
			limits,
		};
		let evidence = lift.describe()?;
		Ok((lift, evidence))
	}
	fn describe(&self) -> Result<KvnEvidence, CfdError> {
		let grid = self.grid();
		let bump = self.ensemble.bump();
		let mut initial = crate::resources::storage::reserved(grid.dimension(), || {
			CfdError::InvalidInput("initial ensemble readout allocation")
		})?;
		for index in 0..grid.dimension() {
			initial.push(bump.amplitude(index)?);
		}
		Ok(KvnEvidence {
			configuration_dimension: grid.dimension(),
			configuration_bounds: grid.bounds(),
			configuration_cells: grid.cells(),
			configuration_order: grid.order(),
			configuration_boundary: "central periodic numerical closure; truncation leakage requires refinement",
			initial_observables: self.observe(&initial)?,
		})
	}
	/// The configuration grid, which is the ensemble's own.
	#[must_use]
	pub fn grid(&self) -> &ConfigurationGrid {
		self.ensemble.grid()
	}
	/// The ensemble it transports.
	#[must_use]
	pub fn ensemble(&self) -> &SampledEnsemble {
		&self.ensemble
	}
	/// The kinetic energy at every configuration node, for a Born-rule readout.
	/// # Errors
	/// Rejects a model whose energy is not half the squared coordinate norm.
	pub fn kinetic_energy(&self) -> Result<KvnKineticEnergy<'_>, CfdError> {
		KvnKineticEnergy::new(self.grid(), self.model, recipe_limits(self.limits))
	}
	/// Sample the model's drift at every node and assemble the stored generator.
	/// # Errors
	/// Rejects drift failures and sparse resource limits.
	pub fn generator(&self, limits: SparseLimits) -> Result<SparseMatrix, CfdError> {
		self.grid().generator(self.model, limits)
	}
	/// The stored side's own initial vector.
	fn stored_initial(&self) -> Result<Vec<Complex64>, CfdError> {
		let bump = self.ensemble.bump();
		self.grid().initial_bump(bump.center(), bump.width())
	}
	pub(super) const fn streamed(
		&self,
	) -> &KvnHistoryRecipe<Arc<ConfigurationGrid>, Arc<PolynomialOde>> {
		&self.streamed
	}
	pub(super) fn stored_history(
		&self,
		grid: &TemporalGrid,
		limits: SparseLimits,
	) -> Result<HistorySystem, CfdError> {
		HistorySystem::assemble(
			&self.generator(limits)?,
			&self.stored_initial()?,
			grid,
			limits,
		)
	}
	/// The stored lifted state at the request's end, and the modeled work it took.
	pub(super) fn integrate(
		&self,
		request: ReferenceRequest,
	) -> Result<(Vec<f64>, usize), CfdError> {
		let generator = self.generator(self.limits.sparse())?;
		let initial = self.stored_initial()?.iter().map(|z| z.re).collect();
		integrate_lifted(initial, generator.nnz(), request, |_, state| {
			let mut derivative = vec![0.; state.len()];
			for (row, column, value) in generator.entries() {
				derivative[row] += value.re * state[column];
			}
			Ok(derivative)
		})
	}
	fn observe(&self, state: &[Complex64]) -> Result<ConfigurationObservables, CfdError> {
		self.grid()
			.observables(state, |sample| self.model.energy(sample))
	}
	pub(super) fn read(
		&self,
		time: f64,
		side: TemporalNodeSide,
		state: &[Complex64],
	) -> Result<EnsembleReadout, CfdError> {
		let ConfigurationObservables {
			probability,
			boundary_probability,
			coordinate_means,
			coordinate_variances,
			mean_kinetic_energy,
		} = self.observe(state)?;
		Ok(EnsembleReadout {
			time,
			side,
			probability,
			boundary_probability,
			coordinate_means,
			coordinate_variances,
			mean_energy: mean_kinetic_energy,
			provenance: "ensemble expectation over the transported sampled ensemble, conditional on this node; not a trajectory value",
		})
	}
}
const fn recipe_limits(limits: LiftLimits) -> KvnRecipeLimits {
	KvnRecipeLimits {
		max_dimension: limits.max_dimension,
		max_bytes: limits.max_bytes,
		max_query_work: 100_000_000,
	}
}

/// What a `KvN` lift reads out at one time: expectations over the transported ensemble.
///
/// They are conditional on the time that was read, and they are not a trajectory's values.
#[derive(Clone, Debug, serde::Serialize)]
pub struct EnsembleReadout {
	/// Physical time.
	pub time: f64,
	/// Where in its slab that time was read.
	pub side: TemporalNodeSide,
	/// Squared norm of the node block, which every expectation is divided by.
	pub probability: f64,
	/// The part of it in the grid's outermost cells.
	pub boundary_probability: f64,
	/// Every coordinate's expectation.
	pub coordinate_means: Vec<f64>,
	/// Every coordinate's variance.
	pub coordinate_variances: Vec<f64>,
	/// The energy's expectation, which is not the energy of the coordinate means.
	pub mean_energy: f64,
	/// What kind of value this is.
	pub provenance: &'static str,
}

/// How a `KvN` lift was built.
#[derive(Clone, Debug, serde::Serialize)]
pub struct KvnEvidence {
	/// Nodes of the configuration grid.
	pub configuration_dimension: usize,
	/// The grid's bounds on every axis.
	pub configuration_bounds: (f64, f64),
	/// Cells on each axis.
	pub configuration_cells: usize,
	/// Nodal order of each cell.
	pub configuration_order: usize,
	/// How the grid is closed at its bounds.
	pub configuration_boundary: &'static str,
	/// The initial ensemble, read out before any time has passed.
	pub initial_observables: ConfigurationObservables,
}
