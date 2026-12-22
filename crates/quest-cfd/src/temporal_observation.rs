//! Bounded amplitude interpolation of DG histories, preserving interference.
#![allow(
	clippy::arithmetic_side_effects,
	clippy::indexing_slicing,
	reason = "The admitted layout bounds every history index of an interpolation"
)]
use crate::{CfdError, temporal_layout::InterpolationWeights};
use quest_numerics::Complex64;

/// Per-coordinate reference query admission. Caller callback costs are declarations.
#[derive(Clone, Copy, Debug)]
pub struct TemporalInterpolationLimits {
	pub max_dimension: usize,
	pub max_bytes: usize,
	pub max_query_work: usize,
	pub amplitude_query_work: usize,
	pub amplitude_query_scratch_bytes: usize,
	pub amplitude_source_retained_bytes: usize,
}
impl Default for TemporalInterpolationLimits {
	fn default() -> Self {
		Self {
			max_dimension: usize::MAX,
			max_bytes: 1_048_576,
			max_query_work: 1_000_000,
			amplitude_query_work: 1,
			amplitude_query_scratch_bytes: 0,
			amplitude_source_retained_bytes: 0,
		}
	}
}
/// Costs of one recovered configuration amplitude; no measurement circuit is implied.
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
	resources: TemporalInterpolationResources,
}
const fn invalid() -> CfdError {
	CfdError::InvalidInput("temporal interpolation admission, index or amplitude")
}
impl TemporalInterpolation {
	/// Admit reading the history amplitudes these weights combine.
	/// # Errors
	/// Rejects a history dimension or byte/work costs beyond the budgets.
	pub fn new(
		weights: InterpolationWeights,
		limits: TemporalInterpolationLimits,
	) -> Result<Self, CfdError> {
		let amplitude_queries = weights.weights().len();
		let retained_bytes = size_of::<Self>();
		let query_peak_bytes = retained_bytes
			.checked_add(limits.amplitude_source_retained_bytes)
			.and_then(|v| v.checked_add(limits.amplitude_query_scratch_bytes))
			.and_then(|v| v.checked_add(256))
			.ok_or_else(invalid)?;
		let query_work = limits
			.amplitude_query_work
			.checked_add(64)
			.and_then(|v| v.checked_mul(amplitude_queries))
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
	/// Recover one physical configuration amplitude from physical history amplitudes.
	/// Apply the inverse's physical scaling before or after this linear map, exactly
	/// once. Squaring this result preserves temporal interference. The callback must
	/// follow its declared storage/work costs; it is a classical/reference query.
	/// # Errors
	/// Rejects invalid indices, callback errors and nonfinite input/output amplitudes.
	pub fn amplitude(
		&self,
		configuration: usize,
		mut query: impl FnMut(usize) -> Result<Complex64, CfdError>,
	) -> Result<Complex64, CfdError> {
		let mut sum = Complex64::new(0., 0.);
		for (node, &weight) in self.weights.weights().iter().enumerate() {
			let value = query(self.history_index(configuration, node)?)?;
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
