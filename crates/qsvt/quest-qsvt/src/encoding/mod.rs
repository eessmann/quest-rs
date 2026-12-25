//! Projected unitary encodings, logical spaces, layouts, and dense references.
mod builder;
mod dense;
pub(crate) mod matrix;
mod pauli;
mod projection;
mod space;

pub use builder::{
	AssumeUnitarity, CheckUnitarity, EncodingBuilder, ExplicitUnitaryPremise, Missing,
	Normalization, OracleUnitarityEvidence, Present, ProjectedEncoding,
};
pub use dense::{DenseEncodingBuilder, DenseNormalization};
pub use pauli::{PauliDecomposition, PauliLimits, decompose_pauli};
pub use projection::{OperandLayout, Projection, ProjectionControl, ProjectionSpace};
pub use space::{Left, LogicalSpace, ProjectorKind, Right};
