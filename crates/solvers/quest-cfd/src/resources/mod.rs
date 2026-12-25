//! Arbitrary-width state sizing, constructed encoding costs and storage helpers.

pub mod constructed;
mod sizing;
pub(crate) mod storage;

pub use sizing::{
	ResourceEstimate, ResourceRequest, SymbolicEstimate, estimate, estimate_carleman,
	estimate_symbolic,
};
