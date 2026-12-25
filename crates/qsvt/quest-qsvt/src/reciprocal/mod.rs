//! Resource-bounded reciprocal synthesis with explicit physical spectral evidence.
//!
//! The supplied encoding is for A adjoint: odd SVT then maps b to A pseudoinverse b.
//! No dense matrix, SVD or normal equations are required by this interface.
mod polynomial;
mod spectrum;

pub use polynomial::ReciprocalPolynomial;
pub use spectrum::{SpectralBounds, SpectralEvidence};
