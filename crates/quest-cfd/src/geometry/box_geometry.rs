//! The Cartesian box every box discretization shares, checked in one place.
use crate::{CfdError, geometry::simplex::BoxBoundary};

/// An admitted square or cube, uniformly divided and triangulated, with its boundary condition.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BoxGeometry {
	dimension: usize,
	subdivisions: u32,
	extent: f64,
	boundary: BoxBoundary,
}
impl BoxGeometry {
	/// Admit a box of side `extent` with `subdivisions` cells along each axis.
	/// # Errors
	/// Rejects dimensions other than two and three, an empty or nonfinite box, mixed facets
	/// (which need an explicit mesh) and a nonfinite lid.
	pub fn new(
		dimension: usize,
		subdivisions: u32,
		extent: f64,
		boundary: BoxBoundary,
	) -> Result<Self, CfdError> {
		if ![2, 3].contains(&dimension)
			|| subdivisions == 0
			|| !extent.is_finite()
			|| extent <= 0.
			|| boundary == BoxBoundary::Mixed
			|| matches!(boundary, BoxBoundary::Cavity { lid_speed } if !lid_speed.is_finite())
		{
			return Err(CfdError::InvalidInput("invalid box geometry"));
		}
		Ok(Self {
			dimension,
			subdivisions,
			extent,
			boundary,
		})
	}
	/// Physical space dimension.
	#[must_use]
	pub const fn dimension(&self) -> usize {
		self.dimension
	}
	/// Cells along each axis, before triangulation.
	#[must_use]
	pub const fn subdivisions(&self) -> u32 {
		self.subdivisions
	}
	/// Side length.
	#[must_use]
	pub const fn extent(&self) -> f64 {
		self.extent
	}
	/// Condition on the exterior facets.
	#[must_use]
	pub const fn boundary(&self) -> BoxBoundary {
		self.boundary
	}
	/// Whether opposite faces are identified.
	#[must_use]
	pub const fn is_periodic(&self) -> bool {
		matches!(self.boundary, BoxBoundary::Periodic)
	}
	/// Tangential x velocity of the face at y=L; zero in a periodic box.
	#[must_use]
	pub const fn lid_speed(&self) -> f64 {
		match self.boundary {
			BoxBoundary::Cavity { lid_speed } => lid_speed,
			BoxBoundary::Periodic | BoxBoundary::Mixed => 0.,
		}
	}
	/// Local velocity coefficients and constraint rank at one BDM order, without assembling.
	///
	/// Each cell has `d(d+1)` BDM1 or `d(d+1)(d+2)/2` BDM2 coefficients and one or `d+1`
	/// divergence modes; each constrained facet has `d` or `d(d+1)/2` normal modes. A closed or
	/// periodic connected box has exactly one pressure dependency.
	/// # Errors
	/// Rejects orders other than one and two, and counts that overflow.
	pub fn chart_dimensions(&self, order: usize) -> Result<(usize, usize), CfdError> {
		let d = self.dimension;
		let (local_modes, facet_modes, divergence_modes, simplices, sides) = match (order, d) {
			(1, 2) => (6, 2, 1, 2, 4),
			(1, 3) => (12, 3, 1, 6, 12),
			(2, 2) => (12, 3, 3, 2, 4),
			(2, 3) => (30, 6, 4, 6, 12),
			_ => {
				return Err(CfdError::Unsupported(
					"physical box order requires BDM1 or BDM2".into(),
				));
			}
		};
		self.counts(local_modes, facet_modes, divergence_modes, simplices, sides)
			.ok_or(CfdError::InvalidInput("box dimension overflow"))
	}
	fn counts(
		&self,
		local_modes: usize,
		facet_modes: usize,
		divergence_modes: usize,
		simplices: usize,
		sides: usize,
	) -> Option<(usize, usize)> {
		let n = usize::try_from(self.subdivisions).ok()?;
		let side = if self.dimension == 2 {
			n
		} else {
			n.checked_mul(n)?
		};
		let cells = side.checked_mul(n)?.checked_mul(simplices)?;
		let boundary = if self.is_periodic() {
			0
		} else {
			side.checked_mul(sides)?
		};
		// Every facet but those on the boundary belongs to two cells.
		let facets = cells
			.checked_mul(self.dimension.checked_add(1)?)?
			.checked_add(boundary)?
			.checked_div(2)?;
		let rank = facets
			.checked_mul(facet_modes)?
			.checked_add(cells.checked_mul(divergence_modes)?.checked_sub(1)?)?;
		Some((cells.checked_mul(local_modes)?, rank))
	}
}
