//! Bounded amplitude interpolation of DG histories, preserving interference.
#![allow(
	clippy::arithmetic_side_effects,
	clippy::indexing_slicing,
	reason = "The admitted layout bounds every history index of an interpolation"
)]
use crate::{
	CfdError,
	histories::temporal_layout::InterpolationWeights,
	readout::coordinate_values::{AmplitudeRecipe, admit_recipe},
};
use quest_numerics::Complex64;

/// Budgets of one recovered configuration amplitude, spent on the interpolation and on the
/// recipe that each call passes.
#[derive(Clone, Copy, Debug)]
pub struct TemporalInterpolationLimits {
	pub max_dimension: usize,
	pub max_bytes: usize,
	pub max_query_work: usize,
	/// Live payload the caller owns besides the recipe.
	pub external_retained_bytes: usize,
}
impl Default for TemporalInterpolationLimits {
	fn default() -> Self {
		Self {
			max_dimension: usize::MAX,
			max_bytes: 1_048_576,
			max_query_work: 1_000_000,
			external_retained_bytes: 0,
		}
	}
}
/// Costs of one recovered configuration amplitude before any recipe's own are added; no
/// measurement circuit is implied.
#[derive(Clone, Copy, Debug, serde::Serialize)]
pub struct TemporalInterpolationResources {
	pub retained_bytes: usize,
	pub query_peak_bytes: usize,
	pub query_work: usize,
	pub amplitude_queries: usize,
}
/// One-sided slab-local interpolation of configuration amplitudes, not probabilities.
///
/// The same coefficients define a rectangular linear map with one disjoint row per
/// configuration index. Its operator norm is the Euclidean norm of the weights.
/// A coherent implementation must separately encode that map and pay its success
/// normalization; this scalar reference does not perform coherent time projection.
#[derive(Clone, Debug)]
pub struct TemporalInterpolation {
	weights: InterpolationWeights,
	limits: TemporalInterpolationLimits,
	resources: TemporalInterpolationResources,
}
const fn invalid() -> CfdError {
	CfdError::InvalidInput("temporal interpolation admission, index or amplitude")
}
impl TemporalInterpolation {
	/// Admit combining these weights' history amplitudes, whatever recipe supplies them.
	/// # Errors
	/// Rejects a history dimension, or interpolation costs that already exceed the budgets.
	pub fn new(
		weights: InterpolationWeights,
		limits: TemporalInterpolationLimits,
	) -> Result<Self, CfdError> {
		let amplitude_queries = weights.weights().len();
		let retained_bytes = size_of::<Self>();
		let query_peak_bytes = retained_bytes
			.checked_add(limits.external_retained_bytes)
			.and_then(|v| v.checked_add(256))
			.ok_or_else(invalid)?;
		let query_work = amplitude_queries
			.checked_mul(64)
			.and_then(|v| v.checked_add(64))
			.ok_or_else(invalid)?;
		if weights.layout().dimension() > limits.max_dimension
			|| query_peak_bytes > limits.max_bytes
			|| query_work > limits.max_query_work
		{
			return Err(invalid());
		}
		Ok(Self {
			weights,
			limits,
			resources: TemporalInterpolationResources {
				retained_bytes,
				query_peak_bytes,
				query_work,
				amplitude_queries,
			},
		})
	}
	#[must_use]
	pub const fn weights(&self) -> &InterpolationWeights {
		&self.weights
	}
	#[must_use]
	pub const fn resources(&self) -> TemporalInterpolationResources {
		self.resources
	}
	/// Logical column of the original history, without encoding or flag qubits.
	/// # Errors
	/// Rejects configuration indices and nodes outside the layout.
	pub fn history_index(&self, configuration: usize, node: usize) -> Result<usize, CfdError> {
		let layout = self.weights.layout();
		if configuration >= layout.configuration_dimension() {
			return Err(invalid());
		}
		Ok(layout.node(self.weights.slab(), node)?.node_block().start + configuration)
	}
	/// The recipe's declared costs must fit what the interpolation leaves of its budgets.
	fn admit(&self, recipe: &(impl AmplitudeRecipe + ?Sized)) -> Result<(), CfdError> {
		let costs = admit_recipe(recipe, self.weights.layout().dimension())?;
		let bytes = costs
			.live_bytes()?
			.checked_add(self.resources.query_peak_bytes)
			.ok_or_else(invalid)?;
		let work = costs
			.query_work
			.checked_mul(self.resources.amplitude_queries)
			.and_then(|v| v.checked_add(self.resources.query_work))
			.ok_or_else(invalid)?;
		if bytes > self.limits.max_bytes || work > self.limits.max_query_work {
			return Err(invalid());
		}
		Ok(())
	}
	/// Recover one physical configuration amplitude from a whole history of physical
	/// amplitudes. Apply the inverse's physical scaling before or after this linear map,
	/// exactly once. Squaring this result preserves temporal interference. This is a
	/// classical/reference query.
	/// # Errors
	/// Rejects a recipe of any other dimension or beyond the budgets before querying it, and
	/// invalid indices, recipe errors and nonfinite input/output amplitudes.
	pub fn amplitude(
		&self,
		configuration: usize,
		history: &(impl AmplitudeRecipe + ?Sized),
	) -> Result<Complex64, CfdError> {
		self.admit(history)?;
		let mut sum = Complex64::new(0., 0.);
		for (node, &weight) in self.weights.weights().iter().enumerate() {
			let value = history.amplitude(self.history_index(configuration, node)?)?;
			if !value.re.is_finite() || !value.im.is_finite() {
				return Err(invalid());
			}
			sum += value * weight;
		}
		if !sum.re.is_finite() || !sum.im.is_finite() {
			return Err(invalid());
		}
		Ok(sum)
	}
}
