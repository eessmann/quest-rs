//! Type and memory constraints independent of lowering.
mod call;
use super::{Block, Body, Context, Instruction, Owner, Signature};
use crate::{
	classical::ScalarType,
	semantic::{ErrorKind, SemanticError},
	ssa::{self, InstructionKind as K, Type, ValueId},
};
pub(super) use call::last_invocation;

pub(super) fn check<R: Owner>(
	context: &Context<'_, R>,
	region: &Signature<'_, R>,
	block: &Block<R>,
	item: &Instruction<R>,
) -> Result<(), SemanticError> {
	if matches!(region.body, Body::Coherent(..)) && !binding(&item.kind) {
		return Err(SemanticError::invalid(
			"expected scalar work in caller bindings",
		));
	}
	if let Body::Region(legacy) = region.body {
		if legacy.gate && !gate_compatible(&item.kind) {
			return Err(SemanticError::invalid(
				"nonunitary effect in gate declaration",
			));
		}
		// The original verifier checks local order in its call graph pass.
		// Preserve its diagnostic precedence while the two forms coexist.
	} else if !matches!(item.kind, K::Call { .. }) {
		local_order(item)?;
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
		K::Call { .. } => return call::verify(context, region, block, item),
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

fn slot<'a, R: Owner>(
	context: &Context<'a, R>,
	block: &Block<R>,
	id: ssa::SlotId,
) -> Result<&'a ssa::Slot<R>, SemanticError> {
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

fn place_type<R: Owner>(
	context: &Context<'_, R>,
	block: &Block<R>,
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
fn pure_types<R: Owner>(
	context: &Context<'_, R>,
	item: &Instruction<R>,
) -> Result<Vec<Type>, SemanticError> {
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
fn array_type<R: Owner>(
	context: &Context<'_, R>,
	values: &[ValueId],
) -> Result<Type, SemanticError> {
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
pub(super) fn terminator<R: Owner>(
	context: &Context<'_, R>,
	region: &Signature<'_, R>,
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
			let returned = value.map_or(Ok(&Type::Void), |id| context.ty(id))?;
			if returned != region.result || *input != memory {
				return Err(SemanticError::invalid("return type or memory mismatch"));
			}
		}
		ssa::Terminator::End { memory: input } => {
			if region.body.allows_controls() {
				return Err(SemanticError::invalid("end is not a unitary gate effect"));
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

// Check the candidate's own operands, including unused definitions and
// every factor of a zero power. Only a unitary destination permits a
// signed input. A proven nonnegative source expression is stored as Known.
fn repetition<R: Owner>(
	context: &Context<'_, R>,
	repeat: &ssa::Repetition,
	unitary: bool,
) -> Result<(), SemanticError> {
	let ssa::Repetition::Loop(factors) = repeat else {
		return Ok(());
	};
	let mut dynamic = false;
	for factor in factors {
		let signed = match factor {
			ssa::PowerFactor::Value(id) => {
				dynamic = true;
				match context.ty(*id)? {
					Type::Scalar(ScalarType::Uint(_)) => false,
					Type::Scalar(ScalarType::Int(_)) => true,
					_ => return Err(SemanticError::invalid("gate power requires int or uint")),
				}
			}
			ssa::PowerFactor::Known(value) => {
				if !(i128::from(i64::MIN)..=i128::from(u64::MAX)).contains(value) {
					return Err(SemanticError::invalid(
						"power factor exceeds the scalar range",
					));
				}
				*value < 0
			}
		};
		if signed && !unitary {
			return Err(SemanticError::invalid(
				"signed repetition requires a unitary routine",
			));
		}
	}
	if !dynamic {
		return Err(SemanticError::invalid(
			"counted loop requires a runtime factor",
		));
	}
	Ok(())
}

fn modifiers_check<R: Owner>(
	context: &Context<'_, R>,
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

pub(super) fn local_order<R: Owner>(
	item: &Instruction<R>,
) -> Result<Option<ssa::Order>, SemanticError> {
	if ordered(&item.kind) != item.order.is_some() {
		return Err(SemanticError::invalid("missing or unexpected order token").at(item.span));
	}
	Ok(item.order)
}

// Classify potential failures independently of construction. Arithmetic
// remains ordered even when the particular inputs happen to be safe.
// Initializing storage can fail on a repeated visit. Whole assignments
// can encounter uninitialized storage. An unindexed read, by contrast,
// has a definite-assignment proof. Builtin repetition overflow only
// exhausts the step limit. Calls are checked bottom-up by the call graph.
const fn ordered<R, M>(kind: &K<R, M>) -> bool {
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

// The caller may check a scalar before the coherent walk. Even a gate
// with no linear operands would execute an effect during that check.
// Pure array literals may feed scalar indexing. Check their dimensions,
// element types and the index independently in pure_types.
const fn binding<R, M>(kind: &K<R, M>) -> bool {
	matches!(
		kind,
		K::Constant(_)
			| K::Array { .. }
			| K::Unary { .. }
			| K::Binary { .. }
			| K::Cast { .. }
			| K::GateParameter { .. }
			| K::Builtin { .. }
			| K::Index { .. }
			| K::Capture { .. }
			| K::RangeAdvance { .. }
			| K::Load { .. }
	)
}

const fn gate_compatible<R, M>(kind: &K<R, M>) -> bool {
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

fn gate_signature<R: Owner>(
	context: &Context<'_, R>,
	gate: crate::GateKind,
	arguments: &[ValueId],
	modifiers: &R::Modifiers,
	operands: usize,
) -> Result<(), SemanticError> {
	let definition = gate.definition();
	if arguments.len() != definition.parameter_count {
		return Err(SemanticError::invalid("gate parameter arity mismatch"));
	}
	for id in arguments {
		real_parameter(context.ty(*id)?)?;
	}
	let controls = match R::modifiers(modifiers) {
		super::tables::Modifiers::Gate(items) => modifiers_check(context, items)?,
		super::tables::Modifiers::Call(call) => {
			repetition(context, &call.repeat, true)?;
			call.controls.len()
		}
	};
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

fn array_storage<R>(storage: &ssa::Slot<R>) -> Result<(), SemanticError> {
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
