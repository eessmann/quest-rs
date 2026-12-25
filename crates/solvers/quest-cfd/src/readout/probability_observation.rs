//! Diagonal `KvN` observations and conditional statistical cost premises.
#![allow(
	clippy::arithmetic_side_effects,
	clippy::indexing_slicing,
	clippy::suboptimal_flops,
	reason = "Admitted dimensions and finite interval arithmetic bound scalar observation formulas"
)]
use crate::{
	CfdError,
	cases::physical_model::PhysicalModel,
	configuration_space::configuration::ConfigurationGrid,
	histories::temporal_layout::{TemporalLayout, TemporalNode},
	lifting::kvn_recipe::KvnRecipeLimits,
	readout::coordinate_values::{
		CoordinateObservable, DataIdentity, ObservableDeclaration, QueryCosts, count_word,
	},
};
use quest_numerics::Interval;
/// Supplied finite closed range of a real diagonal observable, checked on queried values.
/// A finite query test alone does not certify unqueried values for future measurements.
#[derive(Clone, Copy, Debug, serde::Serialize)]
pub struct DiagonalRange {
	lower: f64,
	upper: f64,
}
impl DiagonalRange {
	/// # Errors
	/// Rejects nonfinite or reversed endpoints.
	pub fn new(lower: f64, upper: f64) -> Result<Self, CfdError> {
		if !lower.is_finite() || !upper.is_finite() || lower > upper {
			return Err(CfdError::InvalidInput("diagonal observable range"));
		}
		Ok(Self { lower, upper })
	}
	#[must_use]
	pub const fn lower(self) -> f64 {
		self.lower
	}
	#[must_use]
	pub const fn upper(self) -> f64 {
		self.upper
	}
	#[must_use]
	pub fn contains(self, value: f64) -> bool {
		value.is_finite() && value >= self.lower && value <= self.upper
	}
}
/// Every attempted shot independently repeats complete preparation, inverse and measurement.
/// The joint postselection bound must come from caller evidence, never simulator frequency.
#[derive(Clone, Copy, Debug)]
pub struct SamplingRequest<'a> {
	pub absolute_error: f64,
	pub failure_probability: f64,
	pub joint_success_lower_bound: f64,
	pub success_bound_provenance: &'a str,
	pub max_selected_shots: u64,
	pub max_attempted_shots: u64,
	pub max_provenance_bytes: usize,
	/// A caller bound for all fixed biases of this conditional normalized observable,
	/// including postselection amplification and initial-ensemble to physical-target error.
	/// A raw amplitude-error bound alone is insufficient.
	pub systematic_bias_bound: Option<f64>,
}
/// Statistical estimate conditional on the supplied range/probability and i.i.d. trials.
/// No measurements execute, and neither premise is certified by this planner.
#[derive(Clone, Copy, Debug, serde::Serialize)]
pub struct SamplingPlan<'a> {
	pub selected_shots: u64,
	pub attempted_shots: u64,
	pub range: DiagonalRange,
	pub statistical_absolute_error: f64,
	pub failure_probability: f64,
	pub caller_joint_success_lower_bound: f64,
	pub success_bound_provenance: &'a str,
	pub systematic_bias_bound: Option<f64>,
	pub total_error_bound: Option<f64>,
	pub quantum_measurements_executed: bool,
}
/// Work charged to every attempted shot for turning the measured bits into success flags, a
/// temporal node and a configuration index, before the observable's own selection.
pub const SHOT_DECODE_WORK: usize = 16;
impl SamplingPlan<'_> {
	/// The plan's classical work: decoding and selection on every attempted shot, and one whole
	/// query of the observable on every selected shot.
	pub(crate) fn classical_work(
		&self,
		observable: &ObservableDeclaration,
	) -> Result<[u64; 2], CfdError> {
		let charge = |shots: u64, work: Option<usize>| {
			work.and_then(|work| shots.checked_mul(count_word(work)))
				.ok_or(CfdError::InvalidInput("sampling classical work overflow"))
		};
		Ok([
			charge(
				self.attempted_shots,
				observable.selection_work.checked_add(SHOT_DECODE_WORK),
			)?,
			charge(self.selected_shots, Some(observable.costs.query_work))?,
		])
	}
}
#[allow(
	clippy::cast_possible_truncation,
	clippy::cast_sign_loss,
	clippy::as_conversions,
	reason = "Positive finite values at most 2^53 convert to exact bounded integer shot counts"
)]
fn ceiling_count(value: f64, limit: u64) -> Result<u64, CfdError> {
	if !value.is_finite() || value < 0. || value > 9_007_199_254_740_992. {
		return Err(CfdError::InvalidInput("sampling count not representable"));
	}
	let count = (value.ceil() as u64).max(1);
	if count > limit {
		return Err(CfdError::InvalidInput("sampling shot budget"));
	}
	Ok(count)
}
/// Outward Hoeffding mean bound plus an independent conservative binomial lower-tail bound,
/// for samples in `range`. A caller with an observable passes that observable's own range.
///
/// Reserve delta/2 each for estimation error and failure to collect N successes.
/// `N >= range² ln(4/delta)/(2 epsilon²); M*p_min >= max(2N,8 ln(2/delta))`.
/// Chernoff then bounds `P[successes<N]` by `exp(-M*p_min/8)`. Use the first N
/// successes; conditioning on getting enough successes does not alter their i.i.d. values.
/// Fixed preparation, polynomial, discretization and floating biases are separate.
/// # Errors
/// Rejects invalid premises, absent/budgeted provenance, nonrepresentable counts or shot caps.
#[allow(
	clippy::cast_precision_loss,
	clippy::as_conversions,
	clippy::float_cmp,
	reason = "Admitted counts at most 2^53 are exact; equal endpoints establish a constant range without epsilon proofs"
)]
pub fn plan_sampling<'a>(
	request: &SamplingRequest<'a>,
	range: DiagonalRange,
) -> Result<SamplingPlan<'a>, CfdError> {
	let r = request;
	if r.success_bound_provenance.len() > r.max_provenance_bytes
		|| r.success_bound_provenance.trim().is_empty()
		|| !r.absolute_error.is_finite()
		|| r.absolute_error <= 0.
		|| !r.failure_probability.is_finite()
		|| r.failure_probability <= 0.
		|| r.failure_probability >= 1.
		|| !r.joint_success_lower_bound.is_finite()
		|| r.joint_success_lower_bound <= 0.
		|| r.joint_success_lower_bound > 1.
		|| r.systematic_bias_bound
			.is_some_and(|x| !x.is_finite() || x < 0.)
	{
		return Err(CfdError::InvalidInput("sampling premises or provenance"));
	}
	let delta = Interval::point(r.failure_probability)?;
	let width = Interval::point(range.upper)?.checked_sub(Interval::point(range.lower)?)?;
	// Constant outcomes have zero statistical variation even when epsilon² underflows.
	let count = if range.lower == range.upper {
		0.
	} else {
		width
			.square()?
			.checked_mul(Interval::point(4.)?.checked_div(delta)?.ln()?)?
			.checked_div(
				Interval::point(2.)?.checked_mul(Interval::point(r.absolute_error)?.square()?)?,
			)?
			.upper()
	};
	let selected = ceiling_count(count, r.max_selected_shots)?;
	let twice = Interval::point(selected as f64)?
		.checked_mul(Interval::point(2.)?)?
		.upper();
	let tail = Interval::point(8.)?
		.checked_mul(Interval::point(2.)?.checked_div(delta)?.ln()?)?
		.upper();
	let attempted = ceiling_count(
		Interval::point(twice.max(tail))?
			.checked_div(Interval::point(r.joint_success_lower_bound)?)?
			.upper(),
		r.max_attempted_shots,
	)?;
	let total_error_bound = r
		.systematic_bias_bound
		.map(|bias| {
			Ok::<_, CfdError>(
				Interval::point(bias)?
					.checked_add(Interval::point(r.absolute_error)?)?
					.upper(),
			)
		})
		.transpose()?;
	Ok(SamplingPlan {
		selected_shots: selected,
		attempted_shots: attempted,
		range,
		statistical_absolute_error: r.absolute_error,
		failure_probability: r.failure_probability,
		caller_joint_success_lower_bound: r.joint_success_lower_bound,
		success_bound_provenance: r.success_bound_provenance,
		systematic_bias_bound: r.systematic_bias_bound,
		total_error_bound,
		quantum_measurements_executed: false,
	})
}
/// Which temporal nodes of a history a readout keeps.
///
/// A readout locates each history index through its own layout, drops the nodes its projection
/// does not keep, and queries its observable at the index within the node block.
#[derive(Clone, Copy, Debug, serde::Serialize)]
pub enum HistoryProjection {
	/// Every node. The whole history has no physical-time interpretation.
	CoefficientProjection,
	TemporalNode(TemporalNode),
}
impl HistoryProjection {
	/// Reject a node of any other layout.
	pub(crate) fn admit(&self, layout: &TemporalLayout) -> Result<(), CfdError> {
		match self {
			Self::TemporalNode(node) if node.layout() != *layout => Err(CfdError::InvalidInput(
				"history projection from another temporal layout",
			)),
			_ => Ok(()),
		}
	}
	/// Where a history index falls in its node block, if this projection keeps that node.
	pub(crate) fn configuration_index(
		&self,
		layout: &TemporalLayout,
		index: usize,
	) -> Result<Option<usize>, CfdError> {
		let (node, configuration) = layout.locate(index)?;
		Ok(match self {
			Self::CoefficientProjection => Some(configuration),
			Self::TemporalNode(kept) => (*kept == node).then_some(configuration),
		})
	}
	/// How many history coordinates this projection keeps.
	pub(crate) const fn kept(&self, layout: &TemporalLayout) -> usize {
		match self {
			Self::CoefficientProjection => layout.dimension(),
			Self::TemporalNode(_) => layout.configuration_dimension(),
		}
	}
	/// This projection as common input: every rank must keep the same nodes.
	#[cfg(feature = "distributed")]
	pub(crate) fn words(&self) -> [u64; 11] {
		let mut words = [0; 11];
		if let Self::TemporalNode(node) = self {
			words[..3].copy_from_slice(&[1, count_word(node.slab()), count_word(node.node())]);
			words[3..].copy_from_slice(&node.layout().words());
		}
		words
	}
}
/// Compare the model's energy with `1/2 sum a_i²` at zero, on every axis and at one dense state,
/// so that a lifting, another scale or a coupled chart is caught.
fn check_orthonormal_energy(model: &dyn PhysicalModel) -> Result<(), CfdError> {
	let mut state = vec![0.; model.dimension()];
	let check = |state: &[f64], expected: f64| {
		if (model.energy(state)? - expected).abs() > 1e-9 * expected.max(1.) {
			return Err(CfdError::InvalidInput(
				"model energy is not half the squared coordinate norm",
			));
		}
		Ok(())
	};
	check(&state, 0.)?;
	for axis in 0..state.len() {
		state[axis] = 1.;
		check(&state, 0.5)?;
		state[axis] = 0.;
	}
	let mut value = 1.;
	let mut expected = 0.;
	for coordinate in &mut state {
		*coordinate = value;
		expected += 0.5 * value * value;
		value = (value * 1.7 + 0.3) % 1. + 0.1;
	}
	check(&state, expected)
}
/// Full-coordinate chart kinetic energy `1/2 sum a_i²` at a configuration node.
///
/// This diagonal represents a conditional `KvN` ensemble expectation, not energy of its mean.
/// It holds for the mass-orthonormal charts whose energy has no boundary lifting and no other
/// scale, which the constructor checks.
pub struct KvnKineticEnergy<'a> {
	grid: &'a ConfigurationGrid,
	range: DiagonalRange,
	retained_bytes: usize,
	query_work: usize,
	identity: DataIdentity,
}
impl<'a> KvnKineticEnergy<'a> {
	/// Observe `model`'s energy on a configuration grid over all its coordinates.
	/// # Errors
	/// Rejects missing coordinates, nonfinite range, declared storage/work limits, and a model
	/// whose energy is not `1/2 sum a_i²`.
	pub fn new(
		grid: &'a ConfigurationGrid,
		model: &dyn PhysicalModel,
		limits: KvnRecipeLimits,
	) -> Result<Self, CfdError> {
		let dimension = model.dimension();
		let retained_bytes = grid
			.retained_bytes()?
			.checked_add(size_of::<Self>())
			.ok_or(CfdError::InvalidInput("energy recipe bytes"))?;
		let query_work = grid
			.axes()
			.checked_mul(64)
			.and_then(|x| x.checked_add(64))
			.ok_or(CfdError::InvalidInput("energy recipe work"))?;
		let construction_work = grid
			.axis_dimension()
			.checked_mul(16)
			.and_then(|x| x.checked_add(query_work))
			.ok_or(CfdError::InvalidInput("energy construction work"))?;
		if grid.axes() != dimension
			|| grid.dimension() > limits.max_dimension
			|| retained_bytes > limits.max_bytes
			|| construction_work > limits.max_query_work
		{
			return Err(CfdError::InvalidInput(
				"full-coordinate energy recipe admission",
			));
		}
		check_orthonormal_energy(model)?;
		// Monotone identical nonnegative multiply/add order bounds every rounded node value.
		let mut extreme = 0_f64;
		for i in 0..grid.axis_dimension() {
			let x = grid
				.axis_node(i)
				.ok_or(CfdError::InvalidInput("energy range node"))?;
			if !x.is_finite() {
				return Err(CfdError::InvalidInput("nonfinite energy range node"));
			}
			extreme = extreme.max(x.abs());
		}
		let mut maximum = 0.;
		for _ in 0..grid.axes() {
			maximum += 0.5 * extreme * extreme;
		}
		let range = DiagonalRange::new(0., maximum)?;
		Ok(Self {
			grid,
			range,
			retained_bytes,
			query_work,
			identity: DataIdentity::hasher("kvn-kinetic-energy")
				.identity(grid.identity())
				.finish(),
		})
	}
}
impl CoordinateObservable for KvnKineticEnergy<'_> {
	fn dimension(&self) -> usize {
		self.grid.dimension()
	}
	/// Retained bytes include the borrowed grid; a query allocates nothing.
	fn costs(&self) -> QueryCosts {
		QueryCosts {
			retained_bytes: self.retained_bytes,
			query_bytes: 0,
			query_work: self.query_work,
		}
	}
	/// Every node is selected.
	fn selection_work(&self) -> usize {
		1
	}
	fn identity(&self) -> DataIdentity {
		self.identity
	}
	fn range(&self) -> DiagonalRange {
		self.range
	}
	/// No tensor-wide table or point-vector allocation; every coordinate is visited.
	fn value(&self, mut index: usize) -> Result<Option<f64>, CfdError> {
		if index >= self.grid.dimension() {
			return Err(CfdError::InvalidInput("energy configuration index"));
		}
		let mut energy = 0.;
		let radix = self.grid.axis_dimension();
		for _ in 0..self.grid.axes() {
			let value = self
				.grid
				.axis_node(index % radix)
				.ok_or(CfdError::InvalidInput("energy axis node"))?;
			energy += 0.5 * value * value;
			index /= radix;
		}
		if !self.range.contains(energy) {
			return Err(CfdError::InvalidInput("energy observable range/overflow"));
		}
		Ok(Some(energy))
	}
}

#[cfg(test)]
mod tests {
	use super::ceiling_count;
	#[test]
	fn shot_count_conversion_at_exact_binary64_integer_limit() {
		assert_eq!(
			ceiling_count(9_007_199_254_740_992., u64::MAX).ok(),
			Some(9_007_199_254_740_992)
		);
		assert_eq!(
			ceiling_count(9_007_199_254_740_991., u64::MAX).ok(),
			Some(9_007_199_254_740_991)
		);
		assert!(ceiling_count(9_007_199_254_740_992_f64.next_up(), u64::MAX).is_err());
		assert!(ceiling_count(9_007_199_254_740_992., 9_007_199_254_740_991).is_err());
	}
}
