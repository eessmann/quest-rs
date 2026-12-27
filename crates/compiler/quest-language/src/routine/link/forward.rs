//! A modified child of a select or conjugation needs its own call site.
//! Put the modifiers on that call, never on the enclosing operation.
use super::{Entry, Import, Result, RoutineKind, SemanticError};
use crate::{
	Angle,
	semantic::retained::sum,
	ssa::{
		self, CallModifiers, CoherentBody, CoherentInstruction, CoherentOperation, Interface,
		LinearType, RepeatCount, RoutineAngle, RoutineBinding, RoutineBody, RoutineProgram, Slot,
		Type, ValueAllocator,
	},
};

pub(super) struct Forward<'a> {
	entry: &'a Entry,
	kind: RoutineKind,
	angles_first: bool,
	pub(super) target: usize,
}

impl<'a> Forward<'a> {
	pub(super) fn for_view(import: &Import<'a>, target: usize) -> Result<Option<Self>> {
		let entry = import.entry;
		let program = entry.owner.program();
		let definition = program
			.routine(entry.id)
			.ok_or_else(|| SemanticError::invalid("unknown imported definition"))?;
		let angles_first = import.angles_first
			&& definition.parameters.iter().take(entry.angles).any(|id| {
				program
					.slots
					.get(id.index())
					.is_some_and(|slot| matches!(slot.ty, Type::Qubit(_)))
			});
		if matches!(definition.body, RoutineBody::ControlFlow { .. })
			|| (!angles_first
				&& definition.kind == import.kind
				&& !entry.adjoint
				&& entry.controls.is_none()
				&& entry.repeat == RepeatCount::ONE)
		{
			return Ok(None);
		}
		Ok(Some(Self {
			entry,
			kind: import.kind,
			angles_first,
			target,
		}))
	}

	pub(super) fn slots(&self) -> Result<usize> {
		sum([self.entry.width, self.entry.angles])
	}

	pub(super) fn append(
		&self,
		program: &mut RoutineProgram,
		values: &mut ValueAllocator,
	) -> Result<()> {
		let source = self.entry.owner.program();
		let signature = source
			.routine(self.entry.id)
			.ok_or_else(|| SemanticError::invalid("unknown imported definition"))?;
		let id = program.routine_id(program.routines.len());
		let controls = self.entry.controls.as_deref().unwrap_or_default();
		let start = program.slots.len();
		let mut parameters = Vec::with_capacity(self.slots()?);
		let mut angles = Vec::with_capacity(self.entry.angles);
		let mut wires = Vec::with_capacity(self.entry.width);
		let mut linear_arguments = Vec::with_capacity(sum([self.entry.width, 1])?);
		let mut linear_outputs = Vec::with_capacity(sum([self.entry.width, 1])?);
		let mut linear_operands = Vec::with_capacity(self.entry.width);
		let mut linear_results = Vec::with_capacity(self.entry.width);
		for original in signature
			.parameters
			.iter()
			.map(Some)
			.chain(std::iter::repeat_n(None, controls.len()))
		{
			let ty = match original {
				Some(original) => source
					.slots
					.get(original.index())
					.ok_or_else(|| SemanticError::invalid("missing imported parameter"))?
					.ty
					.clone(),
				None => Type::Qubit(1),
			};
			let wire = matches!(ty, Type::Qubit(_));
			let slot = program.slot_id(program.slots.len());
			program.slots.push(Slot {
				id: slot,
				region: id,
				name: String::new(),
				ty,
				mutable: wire,
				reference: wire,
				interface: Interface::Parameter,
			});
			if !self.angles_first || !wire {
				parameters.push(slot);
			}
			if wire {
				if original.is_some() {
					wires.push(wires.len());
				}
				let input = values.allocate_linear(LinearType::Qubit)?;
				let output = values.allocate_linear(LinearType::Qubit)?;
				linear_operands.push(input.id);
				linear_outputs.push(output.id);
				linear_arguments.push(input);
				linear_results.push(output);
			} else {
				let name = program.angle_parameter(slot)?;
				angles.push(RoutineAngle::Expression(
					Angle::parameter(name).map_err(|_| SemanticError::budget("imported angle"))?,
				));
			}
		}
		if self.angles_first {
			// Only change the signature. Each binding and the ordered control
			// suffix already follow their original order within each category.
			let slots = program.slots.iter().skip(start);
			let wires = slots.filter(|slot| matches!(slot.ty, Type::Qubit(_)));
			parameters.extend(wires.map(|slot| slot.id));
		}
		let order = values.allocate_linear(LinearType::Order)?;
		linear_outputs.push(order.id);
		linear_arguments.push(order);
		let call = CoherentInstruction {
			operation: CoherentOperation::Call(RoutineBinding {
				routine: program.routine_id(self.target),
				wires,
				angles,
			}),
			modifiers: CallModifiers {
				controls: controls.to_vec(),
				adjoint: self.entry.adjoint,
				repeat: self.entry.repeat,
			},
			linear_operands,
			linear_results,
			span: None,
		};
		program.routines.push(ssa::Routine {
			id,
			name: String::new(),
			parameters,
			result: Type::Void,
			kind: self.kind,
			body: RoutineBody::Coherent(CoherentBody {
				linear_arguments,
				linear_outputs,
				instructions: vec![call],
				..Default::default()
			}),
		});
		Ok(())
	}
}
