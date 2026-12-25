//! What a lift transports: one physical state, or a compact bump sampled on a configuration grid.
#![allow(
	clippy::arithmetic_side_effects,
	clippy::indexing_slicing,
	clippy::suboptimal_flops,
	reason = "One grid bounds every axis and node index; accumulated values are checked for finiteness"
)]
use super::{EnsembleKind, request::Sampling};
use crate::{
	CfdError,
	cases::ReferenceRequest,
	cases::physical_model::{PhysicalModel, admit_work},
	configuration_space::configuration::ConfigurationGrid,
	lifting::kvn_recipe::{CompactBumpRecipe, KvnRecipeLimits},
	polynomial::{PolynomialOde, ScalingEvidence},
	readout::coordinate_values::{AmplitudeRecipe as _, DataIdentity},
};
use std::sync::Arc;

/// The probability distribution of initial physical states that a lift transports.
#[derive(Clone, Debug)]
pub enum InitialEnsemble {
	/// One state, with certainty.
	Point(Vec<f64>),
	/// A compact bump's samples.
	Sampled(Arc<SampledEnsemble>),
}

/// A compact bump around a centre, sampled with quadrature weights on a configuration grid.
///
/// The bump and the weights are products over the axes. So is each sample's probability, and
/// only the axes' own node probabilities are stored.
#[derive(Debug)]
pub struct SampledEnsemble {
	grid: Arc<ConfigurationGrid>,
	bump: CompactBumpRecipe<Arc<ConfigurationGrid>>,
	/// By axis, then node.
	probabilities: Vec<Vec<f64>>,
}
impl SampledEnsemble {
	pub(super) fn new(
		center: Vec<f64>,
		sampling: Sampling,
		max_dimension: usize,
	) -> Result<Self, CfdError> {
		let axes = center.len();
		let grid = Arc::new(ConfigurationGrid::uniform(
			axes,
			-sampling.extent,
			sampling.extent,
			sampling.cells,
			sampling.order,
			max_dimension,
		)?);
		let bump = CompactBumpRecipe::new(
			Arc::clone(&grid),
			center,
			sampling.width,
			KvnRecipeLimits::default(),
		)?;
		let probabilities = (0..axes)
			.map(|axis| bump.axis_probabilities(axis))
			.collect::<Result<_, _>>()?;
		Ok(Self {
			grid,
			bump,
			probabilities,
		})
	}
	/// The grid whose nodes are the samples.
	#[must_use]
	pub fn grid(&self) -> &ConfigurationGrid {
		&self.grid
	}
	/// The normalized square roots of the samples' probabilities, one amplitude at a time.
	#[must_use]
	pub const fn bump(&self) -> &CompactBumpRecipe<Arc<ConfigurationGrid>> {
		&self.bump
	}
	pub(super) fn shared_grid(&self) -> Arc<ConfigurationGrid> {
		Arc::clone(&self.grid)
	}
	/// How many samples have a positive probability.
	#[must_use]
	pub fn support(&self) -> usize {
		self.probabilities
			.iter()
			.map(|axis| axis.iter().filter(|&&p| p > 0.).count())
			.product()
	}
	/// Visit every sample that has a positive probability.
	/// # Errors
	/// Passes on the visitor's errors.
	pub fn visit_samples(
		&self,
		mut visitor: impl FnMut(f64, &[f64]) -> Result<(), CfdError>,
	) -> Result<(), CfdError> {
		let radix = self.grid.axis_dimension();
		for index in 0..self.grid.dimension() {
			let mut remaining = index;
			let mut probability = 1.;
			for axis in &self.probabilities {
				probability *= axis[remaining % radix];
				remaining /= radix;
			}
			if probability > 0. {
				let state = self
					.grid
					.point(index)
					.ok_or(CfdError::Assembly("ensemble sample index"))?;
				visitor(probability, &state)?;
			}
		}
		Ok(())
	}
	/// One axis's expectation of a function of its coordinate.
	pub(super) fn axis_expectation(&self, axis: usize, value: impl Fn(f64) -> f64) -> f64 {
		self.probabilities[axis]
			.iter()
			.enumerate()
			.filter(|&(_, &probability)| probability > 0.)
			.map(|(node, probability)| {
				probability * value(self.grid.axis_node(node).unwrap_or(f64::NAN))
			})
			.sum()
	}
	/// A sample of the greatest norm: the axes are independent, so each gives its farthest node.
	fn farthest(&self) -> Vec<f64> {
		self.probabilities
			.iter()
			.map(|axis| {
				axis.iter()
					.enumerate()
					.filter(|&(_, &probability)| probability > 0.)
					.filter_map(|(node, _)| self.grid.axis_node(node))
					.fold(0_f64, |farthest, node| farthest.max(node.abs()))
			})
			.collect()
	}
	/// Storage of the grid, the bump and the axes' probabilities.
	pub(super) fn retained_bytes(&self) -> usize {
		self.probabilities
			.iter()
			.fold(self.bump.costs().retained_bytes, |bytes, axis| {
				bytes.saturating_add(size_of_val(axis.as_slice()))
			})
			.saturating_add(size_of::<Self>())
	}
}

impl InitialEnsemble {
	#[must_use]
	pub const fn kind(&self) -> EnsembleKind {
		match self {
			Self::Point(_) => EnsembleKind::Point,
			Self::Sampled(_) => EnsembleKind::Sampled,
		}
	}
	/// Which states it holds, and with what probabilities.
	#[must_use]
	pub fn identity(&self) -> DataIdentity {
		match self {
			Self::Point(state) => DataIdentity::hasher("point-ensemble")
				.words(state.iter().map(|value| value.to_bits()))
				.finish(),
			Self::Sampled(ensemble) => ensemble.bump.identity(),
		}
	}
	/// Every coordinate's first and second moment.
	pub(super) fn moments(&self) -> (Vec<f64>, Vec<f64>) {
		match self {
			Self::Point(state) => (state.clone(), state.iter().map(|x| x * x).collect()),
			Self::Sampled(ensemble) => (0..ensemble.grid.axes())
				.map(|axis| {
					(
						ensemble.axis_expectation(axis, |x| x),
						ensemble.axis_expectation(axis, |x| x * x),
					)
				})
				.unzip(),
		}
	}
	/// The default Carleman scale, twice the greatest norm of any state in the ensemble.
	pub(super) fn scaling(
		&self,
		ode: &PolynomialOde,
		horizon: f64,
	) -> Result<ScalingEvidence, CfdError> {
		match self {
			Self::Point(state) => ode.experimental_scaling(state, horizon),
			Self::Sampled(ensemble) => Ok(ScalingEvidence {
				rc_upper: None,
				corrected_forcing_hypothesis: false,
				status: "experimental scale from the farthest sample of a sampled ensemble; no convergence ratio is claimed for an ensemble".into(),
				..ode.experimental_scaling(&ensemble.farthest(), horizon)?
			}),
		}
	}
	pub(super) fn evidence(&self) -> EnsembleEvidence {
		let identity = self.identity();
		match self {
			Self::Point(state) => EnsembleEvidence::Point {
				identity,
				state: state.clone(),
			},
			Self::Sampled(ensemble) => EnsembleEvidence::Sampled {
				identity,
				center: ensemble.bump.center().to_vec(),
				regularization_width: ensemble.bump.width(),
				samples: ensemble.grid.dimension(),
				support: ensemble.support(),
			},
		}
	}

	/// Integrate the model's own drift from every state, and take the expectation.
	///
	/// The work limit admits all of the trajectories together.
	/// # Errors
	/// Rejects invalid steps and work beyond the request's limit before the first step, then any
	/// numerical failure.
	pub fn classical_reference(
		&self,
		model: &dyn PhysicalModel,
		request: ReferenceRequest,
	) -> Result<EnsembleReference, CfdError> {
		let ReferenceRequest {
			dt,
			steps,
			max_work,
		} = request;
		let trajectories = match self {
			Self::Point(_) => 1,
			Self::Sampled(ensemble) => ensemble.support(),
		};
		let integration_modeled_work = model
			.work_per_step()?
			.checked_mul(trajectories)
			.ok_or(CfdError::InvalidInput("ensemble integration work overflow"))
			.and_then(|work| admit_work(work, steps, max_work))?;
		let mut coordinate_means = vec![0.; model.dimension()];
		let mut mean_energy = 0.;
		let mut add = |probability: f64, state: &[f64]| {
			let state = model.integrate(state, dt, steps, max_work)?;
			for (mean, value) in coordinate_means.iter_mut().zip(&state) {
				*mean += probability * value;
			}
			mean_energy += probability * model.energy(&state)?;
			Ok::<_, CfdError>(())
		};
		match self {
			Self::Point(state) => add(1., state)?,
			Self::Sampled(ensemble) => ensemble.visit_samples(add)?,
		}
		let energy_of_means = model.energy(&coordinate_means)?;
		Ok(EnsembleReference {
			time: dt * f64::from(steps),
			trajectories,
			integration_modeled_work,
			coordinate_means,
			mean_energy,
			energy_of_means,
		})
	}
}

/// An initial ensemble's classical reference: the expectation over its RK4 trajectories.
///
/// A point's expectation is its one trajectory.
#[derive(Clone, Debug, serde::Serialize)]
pub struct EnsembleReference {
	/// Final physical time.
	pub time: f64,
	/// How many states were integrated.
	pub trajectories: usize,
	/// Modeled work of all the trajectories.
	pub integration_modeled_work: usize,
	/// Every coordinate's expectation.
	pub coordinate_means: Vec<f64>,
	/// The energy's expectation, which is what a `KvN` lift reads out.
	pub mean_energy: f64,
	/// The energy of the expected coordinates, which is what a Carleman lift reads out. It leaves
	/// out the ensemble's spread, so it is below the mean energy for anything but a point.
	pub energy_of_means: f64,
}

/// Which initial ensemble a lift transports.
#[derive(Clone, Debug, serde::Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum EnsembleEvidence {
	/// One state.
	Point {
		/// The identity of these data.
		identity: DataIdentity,
		/// Every coordinate.
		state: Vec<f64>,
	},
	/// A compact bump's samples.
	Sampled {
		/// The identity of the grid, centre and width.
		identity: DataIdentity,
		/// The bump's centre.
		center: Vec<f64>,
		/// The bump's radius on each axis.
		regularization_width: f64,
		/// Nodes of the configuration grid.
		samples: usize,
		/// Those that have a positive probability.
		support: usize,
	},
}
