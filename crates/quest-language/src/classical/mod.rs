//! Checked scalar storage and the simulator profile's classical arithmetic.

mod operations;
mod types;
mod typing;
mod value;

pub use types::{FloatWidth, ScalarType, ValueError, Width};
use value::Data;
pub use value::ScalarValue;
