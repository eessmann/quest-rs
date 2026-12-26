//! Type and memory constraints independent of lowering.
mod call;
use super::Context;
use crate::{
	classical::ScalarType,
	semantic::{ErrorKind, SemanticError},
	ssa::{self, Block, Instruction, InstructionKind as K, Type, ValueId},
};

pub(super) fn check(
	context: &Context<'_>,
	block: &Block,
	item: &Instruction,
) -> Result<(), SemanticError> {
	if context
		.program
		.regions
		.get(block.region.index())
		.is_some_and(|region| region.gate)
		&& !gate_compatible(&item.kind)
	{
		return Err(SemanticError::invalid(
			"nonunitary effect in gate declaration",
		));
	}
	let expected = match &item.kind {
		K::Assert { condition, .. } => {
			if context.ty(*condition)? != &Type::Scalar(ScalarType::Bool) {
				return Err(SemanticError::invalid("assertion requires bool"));
			}
			vec![Type::Memory]
		}
		K::Load { place, .. } => vec![place_type(context, block, place)?],
		K::Store {
			place,
			value,
			initializing,
			..
		} => {
			if &place_type(context, block, place)? != context.ty(*value)? {
				return Err(SemanticError::invalid("store type mismatch"));
			}
			if !*initializing && !slot(context, block, place.slot)?.mutable {
				return Err(SemanticError::new(
					ErrorKind::Alias,
					"write to immutable storage",
				));
			}
			vec![Type::Memory]
		}
		K::Input { slot: id, .. } => {
			if slot(context, block, *id)?.interface != ssa::Interface::Input {
				return Err(SemanticError::invalid("invalid input slot"));
			}
			vec![Type::Memory]
		}
		K::AllocateArray { slot: id, .. } => {
			array_storage(slot(context, block, *id)?)?;
			vec![Type::Memory]
		}
		K::CheckedTake { checks } => {
			for check in checks {
				if let ssa::Check::Selection { indices, .. } = check {
					for id in indices {
						integer(context.ty(*id)?)?;
					}
				}
			}
			vec![]
		}
		K::Gate {
			gate,
			arguments,
			modifiers,
		} => {
			gate_signature(
				context,
				*gate,
				arguments,
				modifiers,
				item.linear_operands.len(),
			)?;
			vec![]
		}
		K::Allocate { .. }
		| K::Take { .. }
		| K::Put
		| K::PutHeld
		| K::Payload { .. }
		| K::Barrier { .. }
		| K::Reset => Vec::new(),
		K::Measure => return Ok(()),
		K::Call { .. } => return call::verify(context, block, item),
		_ => pure_types(context, item)?,
	};
	if item
		.results
		.iter()
		.map(|value| &value.ty)
		.ne(expected.iter())
	{
		return Err(SemanticError::invalid(
			"instruction result type or count mismatch",
		));
	}
	Ok(())
}

fn slot<'a>(
	context: &Context<'a>,
	block: &Block,
	id: ssa::SlotId,
) -> Result<&'a ssa::Slot, SemanticError> {
	context
		.program
		.slots
		.get(id.index())
		.filter(|slot| {
			slot.id == id && slot.region == block.region && !matches!(slot.ty, Type::Qubit(_))
		})
		.ok_or_else(|| {
			SemanticError::invalid("foreign or quantum slot in classical storage access")
		})
}

fn place_type(
	context: &Context<'_>,
	block: &Block,
	place: &ssa::Place,
) -> Result<Type, SemanticError> {
	let mut ty = slot(context, block, place.slot)?.ty.clone();
	for index in &place.indices {
		integer(context.ty(*index)?)?;
		ty = ty
			.indexed()
			.ok_or_else(|| SemanticError::invalid("indexing scalar storage"))?;
	}
	Ok(ty)
}
fn pure_types(context: &Context<'_>, item: &Instruction) -> Result<Vec<Type>, SemanticError> {
	Ok(match &item.kind {
		K::RangeAdvance { current, step, end } => {
			let ty = context.ty(*current)?;
			if !matches!(ty, Type::Scalar(ScalarType::Int(_) | ScalarType::Uint(_))) {
				return Err(SemanticError::invalid("range requires int or uint"));
			}
			if context.ty(*step)? != ty || context.ty(*end)? != ty {
				return Err(SemanticError::invalid("range operand types differ"));
			}
			vec![ty.clone(), Type::Scalar(ScalarType::Bool)]
		}
		K::Constant(value) => vec![Type::Scalar(value.ty())],
		K::Unary { operator, value } => {
			let ty = context.ty(*value)?;
			let Type::Scalar(scalar) = ty else {
				return Err(SemanticError::invalid("unary operand must be scalar"));
			};
			let result = scalar
				.unary_result(*operator)
				.map_err(|error| SemanticError::new(ErrorKind::Type, error.to_string()))?;
			vec![Type::Scalar(result)]
		}
		K::Binary {
			operator,
			left,
			right,
		} => {
			let lhs = scalar(context.ty(*left)?)?;
			let rhs = scalar(context.ty(*right)?)?;
			let result = lhs
				.binary_result(*operator, rhs)
				.map_err(|error| SemanticError::new(ErrorKind::Type, error.to_string()))?;
			vec![Type::Scalar(result)]
		}
		K::Cast { value, ty } => {
			if !scalar(context.ty(*value)?)?.can_explicitly_cast_to(*ty) {
				return Err(SemanticError::invalid("undefined explicit scalar cast"));
			}
			vec![Type::Scalar(*ty)]
		}
		K::GateParameter { value } => {
			real_parameter(context.ty(*value)?)?;
			vec![Type::Scalar(ScalarType::Float(
				crate::classical::FloatWidth::F64,
			))]
		}
		K::Array { values } => vec![array_type(context, values)?],
		K::Builtin { name, arguments } => {
			let types = arguments
				.iter()
				.map(|id| scalar(context.ty(*id)?))
				.collect::<Result<Vec<_>, _>>()?;
			vec![Type::Scalar(
				ScalarType::function_result(name, &types)
					.map_err(|error| SemanticError::new(ErrorKind::Type, error.to_string()))?,
			)]
		}
		K::Index { value, index } => {
			integer(context.ty(*index)?)?;
			vec![
				context
					.ty(*value)?
					.indexed()
					.ok_or_else(|| SemanticError::invalid("indexing non-indexable value"))?,
			]
		}
		K::Capture { ty, .. } => {
			scalar(ty)?;
			vec![ty.clone()]
		}
		_ => return Err(SemanticError::invalid("unexpected non-pure instruction")),
	})
}
fn array_type(context: &Context<'_>, values: &[ValueId]) -> Result<Type, SemanticError> {
	let first = values
		.first()
		.ok_or_else(|| SemanticError::invalid("empty array literal"))?;
	let ty = context.ty(*first)?;
	for value in values {
		if context.ty(*value)? != ty {
			return Err(SemanticError::invalid("heterogeneous array literal"));
		}
	}
	match ty {
		Type::Scalar(element) => Ok(Type::Array {
			element: *element,
			dimensions: vec![values.len()],
		}),
		Type::Array {
			element,
			dimensions,
		} => {
			let mut shape = vec![values.len()];
			shape.extend(dimensions);
			Ok(Type::Array {
				element: *element,
				dimensions: shape,
			})
		}
		_ => Err(SemanticError::invalid(
			"array literal elements must be classical",
		)),
	}
}
fn real_parameter(ty: &Type) -> Result<(), SemanticError> {
	if matches!(
		ty,
		Type::Scalar(
			ScalarType::Bool
				| ScalarType::Int(_)
				| ScalarType::Uint(_)
				| ScalarType::Float(_)
				| ScalarType::Angle(_)
		)
	) {
		Ok(())
	} else {
		Err(SemanticError::invalid(
			"gate parameters require real values; bit interpretation requires an explicit cast",
		))
	}
}
pub(super) fn terminator(
	context: &Context<'_>,
	block: &Block,
	term: &ssa::Terminator,
	memory: ValueId,
) -> Result<(), SemanticError> {
	match term {
		ssa::Terminator::Branch { condition, .. } => {
			if context.ty(*condition)? != &Type::Scalar(ScalarType::Bool) {
				return Err(SemanticError::invalid("branch condition must be bool"));
			}
		}
		ssa::Terminator::Return {
			value,
			memory: input,
		} => {
			let region = context
				.program
				.regions
				.get(block.region.index())
				.ok_or_else(|| SemanticError::invalid("missing return region"))?;
			let returned = value.map_or(Ok(&Type::Void), |id| context.ty(id))?;
			if returned != &region.result || *input != memory {
				return Err(SemanticError::invalid("return type or memory mismatch"));
			}
		}
		ssa::Terminator::End { memory: input } => {
			let region = context
				.program
				.regions
				.get(block.region.index())
				.ok_or_else(|| SemanticError::invalid("missing end region"))?;
			if region.id != context.program.entry {
				return Err(SemanticError::invalid(
					"only the program entry can end execution",
				));
			}
			if *input != memory {
				return Err(SemanticError::invalid("end uses stale memory"));
			}
		}
		ssa::Terminator::Jump(_) => {}
	}
	Ok(())
}
fn scalar(ty: &Type) -> Result<ScalarType, SemanticError> {
	if let Type::Scalar(ty) = ty {
		Ok(*ty)
	} else {
		Err(SemanticError::invalid("scalar type required"))
	}
}
fn integer(ty: &Type) -> Result<(), SemanticError> {
	if matches!(
		ty,
		Type::Scalar(ScalarType::Int(_) | ScalarType::Uint(_) | ScalarType::Bit(_))
	) {
		Ok(())
	} else {
		Err(SemanticError::invalid("integer index required"))
	}
}

fn modifiers_check(
	context: &Context<'_>,
	modifiers: &[ssa::GateModifier],
) -> Result<usize, SemanticError> {
	let mut controls = 0usize;
	for modifier in modifiers {
		match modifier {
			ssa::GateModifier::Control { count, .. } => {
				if *count == 0 {
					return Err(SemanticError::invalid("control count must be positive"));
				}
				controls = controls
					.checked_add(*count)
					.ok_or_else(|| SemanticError::budget("control count overflow"))?;
			}
			ssa::GateModifier::Power(value) => {
				if !matches!(
					context.ty(*value)?,
					Type::Scalar(ScalarType::Int(_) | ScalarType::Uint(_))
				) {
					return Err(SemanticError::invalid("gate power requires int or uint"));
				}
			}
			ssa::GateModifier::Inverse | ssa::GateModifier::Adjoint => {}
		}
	}
	Ok(controls)
}

// Classify potential failures independently of construction. Arithmetic
// remains ordered even when the particular inputs happen to be safe.
// Initializing storage can fail on a repeated visit. Whole assignments
// can encounter uninitialized storage. An unindexed read, by contrast,
// has a definite-assignment proof. Builtin repetition overflow only
// exhausts the step limit. Calls are checked bottom-up by the call graph.
pub(super) const fn ordered(kind: &K) -> bool {
	match kind {
		K::Unary { .. }
		| K::Binary { .. }
		| K::Cast { .. }
		| K::GateParameter { .. }
		| K::Builtin { .. }
		| K::Index { .. }
		| K::RangeAdvance { .. }
		| K::Capture { .. }
		| K::Assert { .. }
		| K::Input { .. }
		| K::AllocateArray { .. }
		| K::Store { .. }
		| K::CheckedTake { .. }
		| K::Measure
		| K::Reset => true,
		K::Load { place, .. } => !place.indices.is_empty(),
		K::Constant(_)
		| K::Array { .. }
		| K::Allocate { .. }
		| K::Take { .. }
		| K::Put
		| K::PutHeld
		| K::Gate { .. }
		| K::Barrier { .. }
		| K::Payload { .. }
		| K::Call { .. } => false,
	}
}

const fn gate_compatible(kind: &K) -> bool {
	!matches!(
		kind,
		K::Measure
			| K::Reset
			| K::Payload { .. }
			| K::Input { .. }
			| K::Allocate { .. }
			| K::AllocateArray { .. }
			| K::Assert { .. }
			| K::Store { .. }
	)
}

fn gate_signature(
	context: &Context<'_>,
	gate: crate::GateKind,
	arguments: &[ValueId],
	modifiers: &[ssa::GateModifier],
	operands: usize,
) -> Result<(), SemanticError> {
	let definition = gate.definition();
	if arguments.len() != definition.parameter_count {
		return Err(SemanticError::invalid("gate parameter arity mismatch"));
	}
	for id in arguments {
		real_parameter(context.ty(*id)?)?;
	}
	let controls = modifiers_check(context, modifiers)?;
	let arity = definition
		.intrinsic_controls
		.checked_add(definition.target_count)
		.and_then(|n| n.checked_add(controls))
		.ok_or_else(|| SemanticError::budget("gate arity overflow"))?;
	if operands != arity {
		return Err(SemanticError::invalid("gate operand arity mismatch"));
	}
	Ok(())
}

fn array_storage(storage: &ssa::Slot) -> Result<(), SemanticError> {
	if !storage.mutable
		|| storage.reference
		|| matches!(
			storage.interface,
			ssa::Interface::Parameter | ssa::Interface::Input
		)
		|| !matches!(
			storage.ty,
			Type::Array { .. } | Type::Scalar(ScalarType::Bit(_))
		) {
		return Err(SemanticError::invalid("invalid array allocation"));
	}
	Ok(())
}
