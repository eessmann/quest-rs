//! SSA types, slots, memory places, effect annotations, and gate modifiers.
use super::{RegionId, SlotId, ValueId};
use crate::classical::{ScalarType, Width};

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Type {
	Scalar(ScalarType),
	Array {
		element: ScalarType,
		dimensions: Vec<usize>,
	},
	Qubit(usize),
	Memory,
	Void,
}
impl Type {
	#[must_use]
	pub fn indexed(&self) -> Option<Self> {
		match self {
			Self::Array {
				element,
				dimensions,
			} => {
				let tail = dimensions.get(1..)?;
				Some(if tail.is_empty() {
					Self::Scalar(*element)
				} else {
					Self::Array {
						element: *element,
						dimensions: tail.to_vec(),
					}
				})
			}
			Self::Qubit(_) => Some(Self::Qubit(1)),
			Self::Scalar(ScalarType::Bit(_)) => Width::new(1)
				.ok()
				.map(|width| Self::Scalar(ScalarType::Bit(width))),
			_ => None,
		}
	}
}
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Value {
	pub id: ValueId,
	pub ty: Type,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Interface {
	Local,
	Input,
	Output,
	Parameter,
}
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Slot {
	pub id: SlotId,
	pub region: RegionId,
	pub name: String,
	pub ty: Type,
	pub mutable: bool,
	pub interface: Interface,
	pub reference: bool,
}
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Place {
	pub slot: SlotId,
	pub indices: Vec<ValueId>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Effect {
	Pure,
	Read,
	Write,
	Quantum,
	Observe,
	Call,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum AccessMode {
	Read,
	Write,
	Quantum,
}
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Access {
	pub place: Place,
	pub mode: AccessMode,
}
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum CallArgument {
	Value(ValueId),
	Reference { place: Place, mutable: bool },
}
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum GateModifier {
	Inverse,
	Adjoint,
	Control { positive: bool, count: usize },
	Power(ValueId),
}
