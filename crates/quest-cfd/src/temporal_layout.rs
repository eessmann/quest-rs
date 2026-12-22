//! How a history's coordinates map to slabs, temporal nodes, times and quadrature weights.
//!
//! A stored history and a streamed history built from one [`TemporalGrid`] over the
//! same lifted dimension share one temporal layout (ADR-0011). Readouts ask it for
//! node blocks, one-sided nodes and interpolation weights; nothing recomputes them.
#![allow(
	clippy::arithmetic_side_effects,
	clippy::as_conversions,
	clippy::cast_precision_loss,
	clippy::indexing_slicing,
	clippy::suboptimal_flops,
	reason = "Admitted grids bound every slab, node and history index and keep slab counts exact in binary64"
)]
use crate::CfdError;
use quest_numerics::Interval;
use std::ops::Range;

/// Slab counts up to here convert to binary64 exactly.
const MAX_SLABS: u64 = 1 << 53;

/// Polynomial degree of the causal temporal DG approximation.
///
/// It owns the order's Lobatto nodes, weights and slab stiffness. Every branch on the
/// order is an exhaustive match, so a new order must supply its own table, its
/// interpolation basis and its spectral proof.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub enum TemporalOrder {
	Dg1,
	Dg2,
}
impl TryFrom<usize> for TemporalOrder {
	type Error = CfdError;
	fn try_from(degree: usize) -> Result<Self, CfdError> {
		match degree {
			1 => Ok(Self::Dg1),
			2 => Ok(Self::Dg2),
			_ => Err(CfdError::Unsupported(format!(
				"temporal order {degree}; histories support orders 1 and 2"
			))),
		}
	}
}
impl TemporalOrder {
	#[must_use]
	pub const fn degree(self) -> usize {
		match self {
			Self::Dg1 => 1,
			Self::Dg2 => 2,
		}
	}
	#[must_use]
	pub const fn nodes_per_slab(self) -> usize {
		self.fractions().len()
	}
	/// Lobatto nodes as fractions of a slab, from its left end to its right end.
	const fn fractions(self) -> &'static [f64] {
		match self {
			Self::Dg1 => &[0., 1.],
			Self::Dg2 => &[0., 0.5, 1.],
		}
	}
	/// Reference Lobatto weights; one slab's weights sum to two.
	const fn weights(self) -> &'static [f64] {
		match self {
			Self::Dg1 => &[1., 1.],
			Self::Dg2 => &[1. / 3., 4. / 3., 1. / 3.],
		}
	}
	/// The slab's weak time derivative with its outgoing right trace, by test node then
	/// trial node. A causal history adds the previous slab's right trace separately.
	#[must_use]
	pub const fn stiffness(self) -> &'static [&'static [f64]] {
		match self {
			Self::Dg1 => &[&[0.5, 0.5], &[-0.5, 0.5]],
			Self::Dg2 => &[
				&[0.5, 2. / 3., -1. / 6.],
				&[-2. / 3., 0., 2. / 3.],
				&[1. / 6., -2. / 3., 0.5],
			],
		}
	}
}

/// An admitted horizon, slab count and temporal order.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize)]
pub struct TemporalGrid {
	horizon: f64,
	dt: f64,
	slabs: usize,
	order: TemporalOrder,
}
impl TemporalGrid {
	/// Divide a finite positive horizon into equal slabs.
	/// # Errors
	/// Rejects a nonfinite or nonpositive horizon, no slabs or more than 2⁵³, and a
	/// grid whose slab width, node times or quadrature weights are not representable.
	pub fn new(horizon: f64, slabs: usize, order: TemporalOrder) -> Result<Self, CfdError> {
		if !horizon.is_finite() || horizon <= 0. {
			return Err(CfdError::InvalidInput(
				"temporal horizon must be finite and positive",
			));
		}
		if slabs == 0 || u64::try_from(slabs).map_or(true, |n| n > MAX_SLABS) {
			return Err(CfdError::InvalidInput(
				"temporal slab count must be from 1 to 2^53",
			));
		}
		let dt = horizon / (slabs as f64);
		if !(dt * (slabs as f64)).is_finite()
			|| order.weights().iter().any(|weight| 0.5 * dt * weight <= 0.)
		{
			return Err(CfdError::InvalidInput(
				"temporal node time or quadrature weight is not representable",
			));
		}
		Ok(Self {
			horizon,
			dt,
			slabs,
			order,
		})
	}
	#[must_use]
	pub const fn horizon(&self) -> f64 {
		self.horizon
	}
}

/// One history's coordinates: every slab holds its order's nodes, and every node one
/// block of the history's configuration dimension.
///
/// Histories build it from their own dynamics' dimension, so it always matches the
/// history that reports it. Layouts are compared by value.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize)]
pub struct TemporalLayout {
	grid: TemporalGrid,
	configuration_dimension: usize,
}
impl TemporalLayout {
	/// # Errors
	/// Rejects a zero configuration dimension or a history dimension that overflows.
	pub(crate) fn new(
		grid: &TemporalGrid,
		configuration_dimension: usize,
	) -> Result<Self, CfdError> {
		if configuration_dimension == 0 {
			return Err(CfdError::InvalidInput(
				"history configuration dimension must be positive",
			));
		}
		grid.slabs
			.checked_mul(grid.order.nodes_per_slab())
			.and_then(|nodes| nodes.checked_mul(configuration_dimension))
			.ok_or(CfdError::InvalidInput("history dimension overflow"))?;
		Ok(Self {
			grid: *grid,
			configuration_dimension,
		})
	}
	/// Number of coordinates in one whole history.
	#[must_use]
	pub const fn dimension(&self) -> usize {
		self.slabs() * self.nodes_per_slab() * self.configuration_dimension
	}
	#[must_use]
	pub const fn slabs(&self) -> usize {
		self.grid.slabs
	}
	#[must_use]
	pub const fn order(&self) -> TemporalOrder {
		self.grid.order
	}
	#[must_use]
	pub const fn nodes_per_slab(&self) -> usize {
		self.grid.order.nodes_per_slab()
	}
	/// Number of lifted coordinates in one node block.
	#[must_use]
	pub const fn configuration_dimension(&self) -> usize {
		self.configuration_dimension
	}
	#[must_use]
	pub const fn horizon(&self) -> f64 {
		self.grid.horizon
	}
	/// Width of every slab.
	#[must_use]
	pub const fn dt(&self) -> f64 {
		self.grid.dt
	}
	/// # Errors
	/// Rejects a slab or node outside this layout.
	pub fn node(&self, slab: usize, node: usize) -> Result<TemporalNode, CfdError> {
		if slab >= self.slabs() || node >= self.nodes_per_slab() {
			return Err(CfdError::InvalidInput("temporal node outside the layout"));
		}
		Ok(self.admitted_node(slab, node))
	}
	/// The right end of the last slab, whose node block is the state at the horizon.
	#[must_use]
	pub fn final_node(&self) -> TemporalNode {
		self.admitted_node(self.slabs() - 1, self.nodes_per_slab() - 1)
	}
	/// The node that holds a history index, and the configuration index within its block.
	/// # Errors
	/// Rejects an index outside the history, including the history dimension itself.
	pub fn locate(&self, index: usize) -> Result<(TemporalNode, usize), CfdError> {
		if index >= self.dimension() {
			return Err(CfdError::InvalidInput("history index outside the layout"));
		}
		let block = index / self.configuration_dimension;
		let q = self.nodes_per_slab();
		Ok((
			self.admitted_node(block / q, block % q),
			index % self.configuration_dimension,
		))
	}
	/// The slab's own nodal basis at a fraction of its width.
	///
	/// At a shared time, `(slab, 1)` and `(slab + 1, 0)` keep the two distinct traces.
	/// # Errors
	/// Rejects a slab outside this layout and a fraction outside [0, 1].
	#[allow(
		clippy::float_cmp,
		reason = "Exact endpoint equality determines the one-sided trace"
	)]
	pub fn interpolation(
		&self,
		slab: usize,
		fraction: f64,
	) -> Result<InterpolationWeights, CfdError> {
		if slab >= self.slabs() || !(0. ..=1.).contains(&fraction) {
			return Err(CfdError::InvalidInput(
				"temporal interpolation outside the layout",
			));
		}
		let weights = match self.order() {
			TemporalOrder::Dg1 => [1. - fraction, fraction, 0.],
			TemporalOrder::Dg2 => [
				(1. - fraction) * (1. - 2. * fraction),
				4. * fraction * (1. - fraction),
				fraction * (2. * fraction - 1.),
			],
		};
		let mut squared = Interval::point(0.)?;
		for weight in weights {
			squared = squared.checked_add(Interval::point(weight)?.square()?)?;
		}
		Ok(InterpolationWeights {
			layout: *self,
			slab,
			fraction,
			time: self.dt() * ((slab as f64) + fraction),
			side: if fraction == 0. {
				TemporalNodeSide::SlabLeft
			} else if fraction == 1. {
				TemporalNodeSide::SlabRight
			} else {
				TemporalNodeSide::Interior
			},
			weights,
			norm_upper_bound: squared.sqrt()?.upper(),
		})
	}
	/// This layout as common input for a collective agreement. Nothing decodes it:
	/// code compares layouts by value.
	///
	/// The tag versions the quadrature, the coordinate order and these words.
	#[must_use]
	pub const fn words(&self) -> [u64; 8] {
		[
			0x4447_4849_5354_3032,
			self.horizon().to_bits(),
			self.dt().to_bits(),
			self.slabs() as u64,
			self.order().degree() as u64,
			self.configuration_dimension as u64,
			self.nodes_per_slab() as u64,
			self.dimension() as u64,
		]
	}
	fn admitted_node(&self, slab: usize, node: usize) -> TemporalNode {
		let order = self.order();
		TemporalNode {
			layout: *self,
			slab,
			node,
			time: self.dt() * ((slab as f64) + order.fractions()[node]),
			quadrature_weight: 0.5 * self.dt() * order.weights()[node],
			side: if node == 0 {
				TemporalNodeSide::SlabLeft
			} else if node + 1 == self.nodes_per_slab() {
				TemporalNodeSide::SlabRight
			} else {
				TemporalNodeSide::Interior
			},
			start: (slab * self.nodes_per_slab() + node) * self.configuration_dimension,
		}
	}
}

/// A position in its slab. The two nodes at a shared time are distinct one-sided traces.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub enum TemporalNodeSide {
	SlabLeft,
	Interior,
	SlabRight,
}

/// One Lobatto node of one slab, with the layout it belongs to.
///
/// Its coefficients are configuration-mass-scaled amplitudes without temporal scaling:
/// the quadrature weight belongs to time integrals, never to an instantaneous value.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize)]
pub struct TemporalNode {
	layout: TemporalLayout,
	slab: usize,
	node: usize,
	time: f64,
	quadrature_weight: f64,
	side: TemporalNodeSide,
	start: usize,
}
impl TemporalNode {
	#[must_use]
	pub const fn layout(&self) -> TemporalLayout {
		self.layout
	}
	#[must_use]
	pub const fn slab(&self) -> usize {
		self.slab
	}
	/// Position within the slab, counted from its left end.
	#[must_use]
	pub const fn node(&self) -> usize {
		self.node
	}
	#[must_use]
	pub const fn time(&self) -> f64 {
		self.time
	}
	/// The node's Lobatto weight times half its slab's width.
	#[must_use]
	pub const fn quadrature_weight(&self) -> f64 {
		self.quadrature_weight
	}
	#[must_use]
	pub const fn side(&self) -> TemporalNodeSide {
		self.side
	}
	/// The history indices of this node's lifted state.
	#[must_use]
	pub const fn node_block(&self) -> Range<usize> {
		self.start..self.start + self.layout.configuration_dimension
	}
	#[must_use]
	pub const fn contains(&self, index: usize) -> bool {
		self.configuration_index(index).is_some()
	}
	/// Where a history index falls in this node's block, if it does.
	#[must_use]
	pub const fn configuration_index(&self, index: usize) -> Option<usize> {
		if index >= self.start && index - self.start < self.layout.configuration_dimension {
			Some(index - self.start)
		} else {
			None
		}
	}
	/// This node's block of a whole history vector.
	/// # Errors
	/// Rejects a vector that is not one whole history of this node's layout.
	pub fn values<'a, T>(&self, history: &'a [T]) -> Result<&'a [T], CfdError> {
		if history.len() != self.layout.dimension() {
			return Err(CfdError::InvalidInput(
				"vector is not a whole history of the node's layout",
			));
		}
		Ok(&history[self.node_block()])
	}
}

/// One slab's nodal basis values at an admitted fraction, with the layout they belong to.
///
/// They define a linear map with one row per configuration index, whose operator norm is
/// their Euclidean norm.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize)]
pub struct InterpolationWeights {
	layout: TemporalLayout,
	slab: usize,
	fraction: f64,
	time: f64,
	side: TemporalNodeSide,
	weights: [f64; 3],
	norm_upper_bound: f64,
}
impl InterpolationWeights {
	#[must_use]
	pub const fn layout(&self) -> TemporalLayout {
		self.layout
	}
	#[must_use]
	pub const fn slab(&self) -> usize {
		self.slab
	}
	#[must_use]
	pub const fn fraction(&self) -> f64 {
		self.fraction
	}
	#[must_use]
	pub const fn time(&self) -> f64 {
		self.time
	}
	/// Position within the slab, including one-sided endpoint traces.
	#[must_use]
	pub const fn side(&self) -> TemporalNodeSide {
		self.side
	}
	/// One weight per node of the slab, in node order.
	#[must_use]
	pub fn weights(&self) -> &[f64] {
		&self.weights[..self.layout.nodes_per_slab()]
	}
	/// Outward bound on the weights' Euclidean norm: how far interpolation can amplify a
	/// whole-history amplitude error. It excludes consistency and floating evaluation
	/// error; conditional observable normalization can amplify further.
	#[must_use]
	pub const fn norm_upper_bound(&self) -> f64 {
		self.norm_upper_bound
	}
}
