//! Reusable cases for checking runtime calls against independent definitions.
mod checked;
mod expected;
#[path = "../routines/mod.rs"]
pub mod routines;

pub use checked::caller;
pub use expected::{TOLERANCE, examples, expected_output, expected_profiles};
