//! Bounded coherent encoding portfolio with explicit preparation and oracle costs.
mod composition;
mod lcu_plan;
mod limits;
mod matching_bounds;
mod qrom;
mod sparse_access;
mod structured_maps;

pub use composition::{KroneckerSum, TensorProduct, WeightedLcu};
pub use lcu_plan::{LcuPlan, LcuPlanLimits, LcuPlanResources, LcuStep};
pub use limits::{PortfolioLimits, PortfolioResources};
pub(super) use limits::{
	add, admit, bits, charge_work, count, count_with_work, full_projectors, hash, mul, targets,
	word,
};
pub use matching_bounds::PerMatchingBounds;
pub use qrom::Qrom;
pub use sparse_access::SparseAccessEncoding;
pub use structured_maps::{ArithmeticStencil, ArithmeticStencilTerm, Boundary, StructuredScheme};
