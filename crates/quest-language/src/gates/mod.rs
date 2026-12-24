//! Project-owned gate signatures and phase-exact algebraic definitions.

mod definition;
mod registry;

pub use definition::{
	Adjoint, AngleExpression, Axis, Decomposition, Effect, GateDefinition, GateStep, ParameterTerm,
	ParameterTransform, Primitive,
};
pub use registry::GateKind;
pub(crate) use registry::circuit_registry;
