//! Structured tensor-shift and stencil block encodings.
mod shift;
mod stencil;

pub use shift::{ShiftRegister, TensorShiftEncoding};
pub use stencil::{StructuredStencilEncoding, StructuredStencilTerm};
