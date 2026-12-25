//! Algebraic gate descriptors: effects, adjoint mappings, and exact decompositions.
use super::GateKind;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Effect {
	Unitary,
	Measurement,
	Reset,
	Classical,
	ControlFlow,
}

/// Adjoint parameter mapping in output-parameter order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParameterTransform {
	pub input: usize,
	pub negate: bool,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Adjoint {
	SelfInverse,
	Gate(GateKind),
	Parameters(&'static [ParameterTransform]),
}

/// An exact rational multiple of an input gate parameter. Gate parameters are
/// unwrapped real angles; no modular classical-angle arithmetic is implied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParameterTerm {
	pub input: usize,
	pub numerator: i32,
	pub denominator: u32,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AngleExpression {
	pub terms: &'static [ParameterTerm],
	pub pi_numerator: i32,
	pub pi_denominator: u32,
}
impl AngleExpression {
	pub(super) const fn pi(numerator: i32, denominator: u32) -> Self {
		Self {
			terms: &[],
			pi_numerator: numerator,
			pi_denominator: denominator,
		}
	}
	pub(super) const fn parameter(terms: &'static [ParameterTerm]) -> Self {
		Self {
			terms,
			pi_numerator: 0,
			pi_denominator: 1,
		}
	}
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Axis {
	X,
	Y,
	Z,
}
/// Exact primitive definitions: rotations are exp(-i angle Pauli / 2), phase
/// is diag(1, exp(i angle)), and global phase multiplies by exp(i angle).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Primitive {
	Identity,
	Pauli(Axis),
	Hadamard,
	Swap,
	Rotation(Axis),
	Phase,
	GlobalPhase,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GateStep {
	pub gate: GateKind,
	pub parameters: &'static [AngleExpression],
}
/// Sequence order is execution order (the last matrix multiplies on the left).
///
/// Controlled gates apply the base only when all intrinsic controls are one;
/// the base's global phase therefore becomes a relative phase.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decomposition {
	Primitive(Primitive),
	Sequence(&'static [GateStep]),
	Controlled { base: GateKind, controls: usize },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GateDefinition {
	pub kind: GateKind,
	pub name: &'static str,
	pub rust_variant: &'static str,
	pub target_count: usize,
	pub parameter_count: usize,
	pub intrinsic_controls: usize,
	pub effect: Effect,
	pub adjoint: Adjoint,
	pub decomposition: Decomposition,
}
