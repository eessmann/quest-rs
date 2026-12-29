//! Split the selected gate path into caller work and one linear body.
use super::{Destination, GateDecisions, RoutineId, SemanticError, Values, bytes, ssa};
use crate::{
	GateKind, SourceSpan,
	classical::{FloatWidth, ScalarType},
	semantic::draft::{self, InstructionKind as K},
	ssa::{
		BlockId, CoherentBody, CoherentInstruction, CoherentOperation, LinearId, LinearType, Place,
		RoutineAngle, SlotId, Terminator, Type, ValueId,
		bindings::{Action, BindingBlock, Site, Step, Target},
	},
};
use std::collections::{BTreeMap, BTreeSet};
const RADIANS: Type = Type::Scalar(ScalarType::Float(FloatWidth::F64));

pub(super) struct Names {
	owner: ssa::ProgramId,
	next: usize,
}

impl Names {
	pub(super) fn new(source: &draft::Program) -> Result<Self, SemanticError> {
		let last = source
			.blocks
			.iter()
			.flat_map(|block| {
				block
					.arguments
					.iter()
					.chain(block.instructions.iter().flat_map(|item| &item.results))
			})
			.map(|value| value.id.index())
			.max()
			.unwrap_or(0);
		Ok(Self {
			owner: source.id,
			next: last
				.checked_add(1)
				.ok_or_else(|| SemanticError::budget("binding identity overflow"))?,
		})
	}
	fn next(&mut self) -> Result<ValueId, SemanticError> {
		let id = ValueId::new(self.owner, self.next);
		self.next = self
			.next
			.checked_add(1)
			.ok_or_else(|| SemanticError::budget("binding identity overflow"))?;
		Ok(id)
	}
}

pub(super) struct Gate {
	pub body: CoherentBody,
	pub ordered: bool,
	pub work: Vec<BindingBlock>,
	positions: BTreeMap<SlotId, usize>,
	scalars: Vec<draft::Instruction>,
	radians: BTreeSet<ValueId>,
}

fn call_arguments(
	arguments: Vec<draft::CallArgument>,
	values: &mut Values,
) -> Result<(Vec<ValueId>, Vec<Place>), SemanticError> {
	let count = arguments
		.iter()
		.filter(|arg| matches!(arg, draft::CallArgument::Value(_)))
		.count();
	values.charge(
		count,
		bytes(
			count,
			const { size_of::<RoutineAngle>() + size_of::<ValueId>() },
		)?,
	)?;
	let mut actuals = Vec::with_capacity(count);
	let mut operands = Vec::new();

	for argument in arguments {
		match argument {
			draft::CallArgument::Value(id) => {
				actuals.push(id);
			}
			draft::CallArgument::Reference { place, .. } => {
				operands.push(place);
			}
		}
	}
	Ok((actuals, operands))
}

impl Gate {
	// A colliding call has a source checkpoint but no linear operation.
	// Its kind and order obligations still propagate to every wrapper.
	pub(super) fn calls(&self) -> impl Iterator<Item = RoutineId> {
		self.work
			.iter()
			.flat_map(|block| &block.steps)
			.filter_map(|step| match step.action {
				Action::Quantum {
					target: Target::Call(id),
					..
				} => Some(id),
				_ => None,
			})
	}

	pub(super) fn new(
		row: &ssa::Region,
		slots: &[ssa::Slot],
		values: &mut Values,
	) -> Result<Self, SemanticError> {
		let mut body = CoherentBody::default();
		let mut positions = BTreeMap::new();
		for &id in &row.parameters {
			if slots
				.get(id.index())
				.is_some_and(|slot| slot.ty == Type::Qubit(1))
			{
				positions.insert(id, body.linear_arguments.len());
				body.linear_arguments
					.push(values.define(LinearType::Qubit)?);
			}
		}
		body.linear_arguments
			.push(values.define(LinearType::Order)?);
		body.linear_outputs = body.linear_arguments.iter().map(|value| value.id).collect();
		Ok(Self {
			body,
			positions,
			ordered: false,
			work: Vec::new(),
			scalars: Vec::new(),
			radians: BTreeSet::new(),
		})
	}

	pub(super) fn select(
		mut self,
		blocks: &mut [draft::Block],
		entry: BlockId,
		gates: &GateDecisions,
		names: &mut Names,
		values: &mut Values,
	) -> Result<Self, SemanticError> {
		let mut current = entry;

		loop {
			let block = blocks
				.get_mut(current.index())
				.ok_or_else(|| SemanticError::invalid("missing gate block"))?;
			let count = block.instructions.len();
			values.charge(1, const { 4 * size_of::<BindingBlock>() })?;
			// The source step, scalar IDs and angle-type lookup stay
			// live alongside the new instructions until publication.
			values.charge(count, bytes(count, const { size_of::<Step>() + 128 })?)?;
			let mut steps = Vec::with_capacity(count);
			for item in std::mem::take(&mut block.instructions) {
				steps.push(self.step(steps.len(), item, gates, names, values)?);
			}
			let terminator = block
				.terminator
				.take()
				.ok_or_else(|| SemanticError::invalid("missing gate terminator"))?;
			let next = match &terminator {
				Terminator::Jump(edge) => Some(edge.target),
				Terminator::Branch {
					condition,
					then_edge,
					else_edge,
				} => {
					let choice = gates
						.branches
						.get(condition)
						.ok_or_else(|| SemanticError::invalid("missing static branch decision"))?;
					Some(if *choice {
						then_edge.target
					} else {
						else_edge.target
					})
				}
				Terminator::Return { value: None, .. } => None,
				_ => return Err(SemanticError::invalid("invalid gate exit")),
			};
			self.work.push(BindingBlock {
				index: current.index(),
				terminator: count,
				steps,
				next: next.map(BlockId::index),
			});
			let Some(target) = next else { break };
			current = target;
		}
		let block = blocks
			.get_mut(entry.index())
			.ok_or_else(|| SemanticError::invalid("missing gate entry"))?;
		let memory = block
			.arguments
			.first()
			.ok_or_else(|| SemanticError::invalid("missing binding memory"))?
			.id;
		block.instructions = std::mem::take(&mut self.scalars);
		block.terminator = Some(Terminator::Return {
			value: None,
			memory,
		});
		Ok(self)
	}

	fn step(
		&mut self,
		instruction: usize,
		item: draft::Instruction,
		gates: &GateDecisions,
		names: &mut Names,
		values: &mut Values,
	) -> Result<Step, SemanticError> {
		let span = item.span;
		let start = self.scalars.len();
		let action = match item.kind {
			K::Barrier { places, .. } => {
				self.ordered = true;
				Action::Barrier(places)
			}
			K::Call {
				region,
				arguments,
				controls,
				modifiers,
				repeat,
				..
			} => {
				let (actuals, mut operands) = call_arguments(arguments, values)?;
				let angles = actuals.iter().copied().map(RoutineAngle::Value).collect();
				let wires = (0..operands.len()).collect();
				operands.extend(controls);
				let routine = RoutineId::id(region);
				let operation = CoherentOperation::Call(ssa::RoutineBinding {
					routine,
					wires,
					angles,
				});
				let modifiers = super::coherent_modifiers(gates, &modifiers, repeat)
					.map_err(|error| error.at(span))?;
				let site = self.push(operation, modifiers, &operands, span, values)?;
				Action::Quantum {
					target: Target::Call(routine),
					arguments: actuals,
					operands,
					site,
				}
			}
			K::Gate {
				gate,
				arguments,
				operands,
				modifiers,
				..
			} => {
				let modifiers = super::coherent_modifiers(gates, &modifiers, ssa::RepeatCount::ONE)
					.map_err(|error| error.at(span))?;
				let angles = self.builtin_angles(&arguments, span, names, values)?;
				let site = if gate == GateKind::GlobalPhase && modifiers.controls.is_empty() {
					let [angle] = <[RoutineAngle; 1]>::try_from(angles)
						.map_err(|_| SemanticError::invalid("expected one phase angle"))?;
					values.instructions(1, 0)?;
					let position = self.body.phase.len();
					self.body.phase.push(ssa::PhaseTerm {
						before_instruction: self.body.instructions.len(),
						angle,
						adjoint: modifiers.adjoint,
						repeat: modifiers.repeat,
						span,
					});
					Site::Phase(position)
				} else {
					self.push(
						CoherentOperation::Gate { gate, angles },
						modifiers,
						&operands,
						span,
						values,
					)?
				};
				Action::Quantum {
					target: Target::Gate(gate),
					arguments,
					operands,
					site,
				}
			}
			_ => {
				self.radians.extend(
					item.results
						.iter()
						.filter(|result| result.ty == RADIANS)
						.map(|result| result.id),
				);
				let result = item
					.results
					.first()
					.ok_or_else(|| SemanticError::invalid("expected scalar binding"))?
					.id;
				self.scalars.push(item);
				Action::Scalar(result)
			}
		};
		Ok(Step {
			instruction,
			span,
			scalars: start..self.scalars.len(),
			action,
		})
	}

	fn builtin_angles(
		&mut self,
		arguments: &[ValueId],
		span: Option<SourceSpan>,
		names: &mut Names,
		values: &mut Values,
	) -> Result<Vec<RoutineAngle>, SemanticError> {
		// Count converted scalars before allocating their temporary
		// draft instructions and retained radians.
		values.charge(
			0,
			bytes(
				arguments.len(),
				const {
					size_of::<RoutineAngle>()
						+ 2 * size_of::<draft::Instruction>()
						+ size_of::<ssa::Value>()
				},
			)?,
		)?;
		arguments
			.iter()
			.map(|&id| self.radians(id, span, names))
			.collect()
	}

	// The source expression, including any exact capture leaf, remains in
	// the binding block. Never identify symbolic angles by rounded values.
	fn radians(
		&mut self,
		value: ValueId,
		span: Option<SourceSpan>,
		names: &mut Names,
	) -> Result<RoutineAngle, SemanticError> {
		if self.radians.contains(&value) {
			return Ok(RoutineAngle::Value(value));
		}
		let id = names.next()?;
		self.scalars.push(draft::Instruction {
			results: vec![ssa::Value { id, ty: RADIANS }],
			kind: K::GateParameter { value },
			span,
		});
		Ok(RoutineAngle::Value(id))
	}

	fn push(
		&mut self,
		operation: CoherentOperation,
		modifiers: ssa::CallModifiers,
		operands: &[Place],
		span: Option<SourceSpan>,
		values: &mut Values,
	) -> Result<Site, SemanticError> {
		values.instructions(1, 0)?;
		self.ordered |= operands.iter().any(|place| !place.indices.is_empty());
		let mut seen = BTreeSet::new();
		if operands.iter().any(|operand| !seen.insert(operand.slot)) {
			self.ordered = true;
			return Ok(Site::Collision(modifiers));
		}
		let mut linear_operands = Vec::<LinearId>::with_capacity(operands.len());
		let mut linear_results = Vec::with_capacity(operands.len());
		for operand in operands {
			let position = self
				.positions
				.get(&operand.slot)
				.ok_or_else(|| SemanticError::invalid("missing gate operand"))?;
			let current = self
				.body
				.linear_outputs
				.get_mut(*position)
				.ok_or_else(|| SemanticError::invalid("missing gate wire"))?;
			let result = values.define(LinearType::Qubit)?;
			linear_operands.push(std::mem::replace(current, result.id));
			linear_results.push(result);
		}
		if matches!(operation, CoherentOperation::Gate { .. }) {
			// Source builtins put explicit controls first. Keep source check
			// order and move only that prefix behind intrinsic controls and targets.
			linear_operands.rotate_left(modifiers.controls.len());
			linear_results.rotate_left(modifiers.controls.len());
		}
		let position = self.body.instructions.len();
		self.body.instructions.push(CoherentInstruction {
			operation,
			modifiers,
			linear_operands,
			linear_results,
			span,
		});
		Ok(Site::Operation(position))
	}
}
