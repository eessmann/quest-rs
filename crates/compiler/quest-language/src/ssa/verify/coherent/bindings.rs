//! Check evaluation order against the scalar definitions and the coherent
//! wire program. Do not infer dominance merely from membership of a block.
use super::{
	Call, Op, RADIANS, Result, RoutineBody, RoutineId, SemanticError as Error, Verifier, resources,
};
use crate::ssa::{
	CoherentBody, InstructionKind as K, Place, RoutineAngle, RoutineKind, RoutineProgram, Type,
	ValueId,
	bindings::{Action, BlockSource, EditedSite, Site, Step, Target},
	verify::Block,
};

pub(super) fn inactive_calls(program: &RoutineProgram) -> usize {
	program
		.source
		.iter()
		.flatten()
		.flat_map(|source| &source.path)
		.flat_map(|block| &block.steps)
		.filter(|step| {
			matches!(
				step.action,
				Action::Quantum {
					target: Target::Call(_),
					site: Site::Collision(_),
					..
				}
			)
		})
		.count()
}

impl Verifier<'_> {
	pub(super) fn bindings(&mut self) -> Result<()> {
		let program = self.cfg.context.program.candidate;
		if program.source.is_empty() {
			return Ok(());
		}
		if program.source.len() != program.blocks.len() {
			return Err(Error::invalid("incomplete source block map"));
		}
		for (block, record) in program.blocks.iter().zip(&program.source) {
			let Some(source) = record else { continue };
			let row = program
				.routine(source.routine)
				.filter(|row| row.id == block.region)
				.ok_or_else(|| Error::invalid("foreign source block"))?;
			match &row.body {
				RoutineBody::ControlFlow { .. } if source.path.is_empty() => (),
				RoutineBody::ControlFlow { .. } => {
					return Err(Error::invalid("bindings require a coherent routine"));
				}
				RoutineBody::Coherent(body) => {
					let mut cursor = Cursor {
						verifier: self,
						kind: row.kind,
						block,
						body,
						scalar: 0,
						operation: 0,
						phase: 0,
						ordered: false,
					};
					cursor.check(source)?;
					if cursor.ordered {
						self.binding_order.insert(row.id);
					}
				}
			}
		}
		Ok(())
	}
}

struct Cursor<'a, 'b> {
	verifier: &'b mut Verifier<'a>,
	kind: RoutineKind,
	block: &'a Block<RoutineId>,
	body: &'a CoherentBody,
	scalar: usize,
	operation: usize,
	phase: usize,
	ordered: bool,
}

impl Cursor<'_, '_> {
	fn check(&mut self, source: &BlockSource) -> Result<()> {
		let mut next = Some(source.index);
		let remaining = &mut self.verifier.cfg.remaining;
		resources::work(source.path.len(), remaining)?;
		// The selected successor is fixed. Revisiting a source block
		// would mean a cycle. Source indices need not be dense.
		let mut visited = resources::reserve(source.path.len(), remaining)?;
		visited.extend(source.path.iter().map(|block| block.index));
		visited.sort_unstable();
		visited.dedup();
		if visited.len() != source.path.len() {
			return Err(Error::invalid("cycle in selected gate path"));
		}
		for block in &source.path {
			if next != Some(block.index) || block.terminator != block.steps.len() {
				return Err(Error::invalid("out of order source block"));
			}
			resources::work(block.steps.len(), &mut self.verifier.cfg.remaining)?;
			let mut first = 0;
			for (position, step) in block.steps.iter().enumerate() {
				if step.instruction != position {
					return Err(Error::invalid("out of order caller checkpoint").at(step.span));
				}
				self.step(step).map_err(|error| error.at(step.span))?;
				match &step.action {
					Action::Scalar(_) => (),
					Action::Quantum {
						site: Site::Edited(edit),
						..
					} => {
						self.emissions(edit, &block.steps, first..=position)
							.map_err(|error| error.at(step.span))?;
					}
					Action::Quantum {
						site: Site::Operation(index),
						target: Target::Gate(_),
						operands,
						..
					} if operands.iter().all(|p| p.indices.is_empty())
						&& self.body.instructions.get(*index).is_some_and(|item| {
							item.modifiers.repeat == crate::ssa::RepeatCount::ONE
						}) => {}
					_ => first = position.saturating_add(1),
				}
			}
			next = block.next;
		}
		if next.is_some()
			|| self.scalar != self.block.instructions.len()
			|| self.phase != self.body.phase.len()
			|| self.operation != self.body.instructions.len()
		{
			return Err(Error::invalid("incomplete caller bindings"));
		}
		Ok(())
	}

	// The provenance of every result must terminate in the original
	// source, even after repeated edits. Check coverage with one cursor.
	fn emissions(
		&mut self,
		edit: &EditedSite,
		steps: &[Step],
		range: std::ops::RangeInclusive<usize>,
	) -> Result<()> {
		let source = |index| {
			let step: &Step = steps
				.get(index)
				.filter(|_| range.contains(&index))
				.ok_or_else(|| Error::invalid("edited gate crosses source boundary"))?;
			let Action::Quantum {
				site: Site::Edited(site),
				..
			} = &step.action
			else {
				return Err(Error::invalid("expected an edited builtin"));
			};
			Ok((step.span, site))
		};
		let remaining = &mut self.verifier.cfg.remaining;
		resources::work(edit.emissions.len(), remaining)?;
		for emission in &edit.emissions {
			let item = self
				.body
				.instructions
				.get(self.operation)
				.ok_or_else(|| Error::invalid("missing emitted instruction"))?;
			let Op::Gate { angles, .. } = &item.operation else {
				return Err(Error::invalid("only builtins can be emitted"));
			};
			resources::work(emission.operands.len(), remaining)?;
			resources::work(emission.arguments.len(), remaining)?;
			if item.span != source(emission.origin)?.0
				|| angles.len() != emission.arguments.len()
				|| item.modifiers.repeat != crate::ssa::RepeatCount::ONE
				|| item.modifiers != emission.modifiers
				|| emission
					.operands
					.iter()
					.any(|(index, _)| !range.contains(index))
			{
				return Err(Error::invalid("invalid emitted gate binding"));
			}
			for (&(index, ordinal), angle) in emission.arguments.iter().zip(angles) {
				if !matches!(angle,RoutineAngle::Value(id) if source(index)?.1.radians.get(ordinal)==Some(id))
				{
					return Err(Error::invalid("wrong angle at emitted gate"));
				}
			}
			self.operation = self.operation.saturating_add(1);
		}
		Ok(())
	}

	fn original(
		&mut self,
		site: &EditedSite,
		target: Target,
		arguments: usize,
		operands: &[Place],
	) -> Result<()> {
		let Target::Gate(gate) = target else {
			return Err(Error::invalid("only a builtin can be replaced"));
		};
		let definition = gate.definition();
		let controls = site.original.controls.len();
		if site.start != self.operation
			|| site.original.repeat != crate::ssa::RepeatCount::ONE
			|| definition.parameter_count != arguments
			|| site.radians.len() != arguments
			|| super::sum([
				definition.target_count,
				definition.intrinsic_controls,
				controls,
			])? != operands.len()
			|| operands.is_empty()
			|| operands.iter().any(|place| !place.indices.is_empty())
		{
			return Err(Error::invalid("invalid edited source gate"));
		}
		let mut slots = resources::reserve(operands.len(), &mut self.verifier.cfg.remaining)?;
		slots.extend(operands.iter().map(|place| place.slot));
		slots.sort_unstable();
		slots.dedup();
		if slots.len() != operands.len() {
			return Err(Error::invalid("colliding source gate cannot be edited"));
		}
		Ok(())
	}

	fn step(&mut self, step: &Step) -> Result<()> {
		let scalars = self
			.block
			.instructions
			.get(step.scalars.clone())
			.filter(|_| step.scalars.start == self.scalar)
			.ok_or_else(|| Error::invalid("out of order scalar binding"))?;
		self.scalar = step.scalars.end;
		match &step.action {
			Action::Scalar(id) => {
				let [item] = scalars else {
					return Err(Error::invalid("mismatched source scalar"));
				};
				if item.span != step.span || item.results.first().is_none_or(|v| v.id != *id) {
					return Err(Error::invalid("mismatched source scalar"));
				}
			}
			Action::Barrier(_) if !scalars.is_empty() => {
				return Err(Error::invalid("unexpected barrier conversion"));
			}
			Action::Barrier(places) => {
				self.ordered = true;
				self.places(places, step.scalars.start)?;
			}
			Action::Quantum {
				target,
				arguments,
				site,
				operands,
			} => {
				self.places(operands, step.scalars.start)?;
				resources::work(arguments.len(), &mut self.verifier.cfg.remaining)?;
				let angles = match site {
					Site::Phase(position) => {
						let term = self
							.body
							.phase
							.get(*position)
							.filter(|term| {
								*position == self.phase
									&& term.before_instruction == self.operation
									&& term.span == step.span
							})
							.ok_or_else(|| Error::invalid("mismatched phase binding"))?;
						if !matches!(target, Target::Gate(crate::GateKind::GlobalPhase))
							|| !operands.is_empty()
						{
							return Err(Error::invalid("unexpected phase operands"));
						}
						self.phase = self.phase.saturating_add(1);
						Some(std::slice::from_ref(&term.angle))
					}
					Site::Operation(position) => {
						let item = self
							.body
							.instructions
							.get(*position)
							.filter(|item| *position == self.operation && item.span == step.span)
							.ok_or_else(|| Error::invalid("mismatched operation binding"))?;
						self.operation = self.operation.saturating_add(1);
						Some(match (&item.operation, target) {
							(Op::Gate { gate, angles }, Target::Gate(expected))
								if gate == expected =>
							{
								angles.as_slice()
							}
							(Op::Call(call), Target::Call(expected))
								if call.routine == *expected
									&& call.wires.iter().copied().eq(0..call.wires.len()) =>
							{
								call.angles.as_slice()
							}
							_ => return Err(Error::invalid("unexpected source operation")),
						})
					}
					Site::Edited(site) => {
						self.original(site, *target, arguments.len(), operands)?;
						None
					}
					Site::Collision(modifiers) => {
						self.ordered = true;
						self.collision(
							*target,
							arguments.len(),
							operands,
							modifiers.controls.len(),
							step.span,
						)?;
						None
					}
				};
				self.actuals(step, *target, arguments, angles)?;
			}
		}
		Ok(())
	}

	// Only a repeated width-one formal can justify a missing linear
	// operation. Its child still participates in kind and cycle checks.
	fn collision(
		&mut self,
		target: Target,
		arguments: usize,
		operands: &[Place],
		controls: usize,
		span: Option<crate::SourceSpan>,
	) -> Result<()> {
		let mut slots = resources::reserve(operands.len(), &mut self.verifier.cfg.remaining)?;
		slots.extend(operands.iter().map(|place| place.slot));
		slots.sort_unstable();
		slots.dedup();
		if slots.len() == operands.len() {
			return Err(Error::invalid(
				"missing linear operation for distinct qubits",
			));
		}
		let (angles, wires) = match target {
			Target::Gate(gate) => {
				let definition = gate.definition();
				(
					definition.parameter_count,
					super::sum([definition.target_count, definition.intrinsic_controls])?,
				)
			}
			Target::Call(id) => {
				let program = self.verifier.cfg.context.program.candidate;
				let child = program
					.routine(id)
					.ok_or_else(|| Error::invalid("missing collision callee"))?;
				if child.kind == RoutineKind::Effectful
					|| (self.kind == RoutineKind::Unitary && child.kind != RoutineKind::Unitary)
				{
					return Err(Error::invalid("invalid collision callee kind"));
				}
				resources::work(child.parameters.len(), &mut self.verifier.cfg.remaining)?;
				let qubits = child
					.parameters
					.iter()
					.filter(|slot| {
						program
							.slots
							.get(slot.index())
							.is_some_and(|s| s.ty == Type::Qubit(1))
					})
					.count();
				self.verifier.calls.push(Call {
					caller: self.block.region,
					callee: id,
					active: false,
					span,
				});
				(child.parameters.len().saturating_sub(qubits), qubits)
			}
		};
		if angles != arguments || wires.checked_add(controls) != Some(operands.len()) {
			return Err(Error::invalid("wrong collision operand count"));
		}
		Ok(())
	}

	fn places(&mut self, places: &[Place], position: usize) -> Result<()> {
		use crate::classical::ScalarType;
		resources::work(places.len(), &mut self.verifier.cfg.remaining)?;
		for place in places {
			let slot = self
				.verifier
				.cfg
				.context
				.program
				.slots
				.get(place.slot.index());
			if slot.is_none_or(|s| {
				s.id != place.slot || s.region != self.block.region || s.ty != Type::Qubit(1)
			}) {
				return Err(Error::invalid("foreign or non-qubit source operand"));
			}
			resources::work(place.indices.len(), &mut self.verifier.cfg.remaining)?;
			for &index in &place.indices {
				if !matches!(
					self.ty(index, position)?,
					Type::Scalar(ScalarType::Bit(_) | ScalarType::Int(_) | ScalarType::Uint(_))
				) {
					return Err(Error::invalid("integer source index required"));
				}
				self.ordered = true;
			}
		}
		Ok(())
	}

	fn ty(&self, id: ValueId, position: usize) -> Result<&Type> {
		self.verifier
			.cfg
			.context
			.values
			.get(&id)
			.filter(|d| d.block == self.block.id && d.order <= position)
			.map(|d| d.ty)
			.ok_or_else(|| Error::invalid("source value must dominate its checkpoint"))
	}

	fn actuals(
		&self,
		step: &Step,
		target: Target,
		arguments: &[ValueId],
		angles: Option<&[RoutineAngle]>,
	) -> Result<()> {
		let mut conversions = self
			.block
			.instructions
			.get(step.scalars.clone())
			.unwrap_or_default()
			.iter();
		if angles.is_some_and(|angles| angles.len() != arguments.len()) {
			return Err(Error::invalid("wrong source angle count"));
		}
		for (position, &actual) in arguments.iter().enumerate() {
			let radians = if *self.ty(actual, step.scalars.start)? == RADIANS {
				actual
			} else {
				let Some(item) = conversions.next() else {
					return Err(Error::invalid("missing radians conversion"));
				};
				if !matches!(target, Target::Gate(_))
					|| !matches!(item.kind,K::GateParameter{value} if value==actual)
					|| item.span != step.span
				{
					return Err(Error::invalid("mismatched radians conversion"));
				}
				item.results
					.first()
					.ok_or_else(|| Error::invalid("missing radians"))?
					.id
			};
			if let Action::Quantum {
				site: Site::Edited(site),
				..
			} = &step.action
				&& site.radians.get(position) != Some(&radians)
			{
				return Err(Error::invalid(
					"wrong retained radians at source checkpoint",
				));
			}
			if let Some(angles) = angles
				&& !matches!(angles.get(position),Some(RoutineAngle::Value(id)) if *id == radians)
			{
				return Err(Error::invalid("wrong angle at source checkpoint"));
			}
		}
		if conversions.next().is_some() {
			return Err(Error::invalid("unconsumed radians conversion"));
		}
		Ok(())
	}
}
