//! Reconstruct caller expressions from the checked checkpoint path. A gate
//! may retain an indexed operand or a collision with no corresponding leaf.
//! Emitting only the linear instructions would erase its first failure.
use super::{
	Action, ControlState, Definitions, Result, Site, Target, Writer, missing, ssa, unsupported,
};
use crate::{
	classical::{FloatWidth, ScalarType, ScalarValue},
	ssa::{CallModifiers, InstructionKind as K, Place, ValueId, bindings::BlockSource},
	syntax::{BinaryOperator, UnaryOperator},
};
use std::collections::HashMap;

type Instruction = ssa::Instruction<ssa::RoutineId, CallModifiers<ssa::Repetition>>;

pub(super) struct Bindings<'a> {
	pub(super) name: &'a str,
	defs: &'a Definitions<'a>,
	instructions: &'a [Instruction],
	positions: HashMap<ValueId, usize>,
	// Instructions before this cursor have already been evaluated in
	// source order. Reusing their pure results cannot introduce a failure.
	cursor: usize,
}
impl<'a> Bindings<'a> {
	pub fn new(defs: &'a Definitions<'a>, name: &'a str, body: &ssa::CoherentBody) -> Result<Self> {
		let table = defs.source.verified().program();
		let instructions = match body.bindings {
			Some(id) => table
				.blocks
				.get(id.index())
				.ok_or_else(missing)?
				.instructions
				.as_slice(),
			None => &[],
		};
		let mut positions = HashMap::new();
		positions
			.try_reserve(instructions.len())
			.map_err(super::super::allocation)?;
		for (i, item) in instructions.iter().enumerate() {
			if let Some(value) = item.results.first() {
				positions.insert(value.id, i);
			}
		}
		Ok(Self {
			name,
			defs,
			instructions,
			positions,
			cursor: 0,
		})
	}
	pub fn refused(&self) -> Box<crate::Diagnostic> {
		unsupported(&format!(
			"routine {} cannot retain scalar checks in source order",
			self.name
		))
	}

	fn checkpoint(&mut self, end: usize) -> Result<()> {
		if self.cursor < end {
			for item in self
				.instructions
				.get(self.cursor..end)
				.ok_or_else(missing)?
			{
				if !matches!(
					item.kind,
					K::Constant(_) | K::Capture { .. } | K::Load { .. } | K::Array { .. }
				) {
					return Err(self.refused());
				}
			}
			self.cursor = end;
		}
		Ok(())
	}
	pub fn finish(&mut self) -> Result<()> {
		self.checkpoint(self.instructions.len())
	}

	pub fn write(
		&mut self,
		w: &mut Writer<'_>,
		body: &ssa::CoherentBody,
		source: &BlockSource,
		mut wires: &[usize],
	) -> Result<()> {
		for step in source.path.iter().flat_map(|b| &b.steps) {
			match &step.action {
				Action::Scalar(_) => continue,
				Action::Barrier(operands) => {
					w.enter()?;
					w.push("    barrier")?;
					self.places(w, operands, &[])?;
				}
				Action::Quantum {
					target,
					arguments,
					operands,
					site,
				} => {
					let phase;
					let modifiers = match site {
						Site::Phase(i) => {
							let term = body.phase.get(*i).ok_or_else(missing)?;
							phase = CallModifiers {
								repeat: term.repeat,
								adjoint: term.adjoint,
								..CallModifiers::default()
							};
							&phase
						}
						Site::Operation(i) => {
							let item = body.instructions.get(*i).ok_or_else(missing)?;
							wires = wires
								.get(item.linear_operands.len()..)
								.ok_or_else(missing)?;
							&item.modifiers
						}
						Site::Collision(m) => m,
						Site::Edited(edit) => &edit.original,
					};
					w.enter()?;
					w.push("    ")?;
					// A replaced builtin still checks its arguments at its original
					// position. Zero power preserves those checks without acting on a wire.
					let repeat = if matches!(site, Site::Edited(_)) {
						0
					} else {
						modifiers.repeat.get()
					};
					if repeat == 1 {
						self.unit_powers(w, step.scalars.start, arguments, operands)?;
					}
					w.power(repeat, modifiers.adjoint)?;
					for &sign in &modifiers.controls {
						w.push(if sign == ControlState::One {
							"ctrl @ "
						} else {
							"negctrl @ "
						})?;
					}
					self.target(w, *target, modifiers.controls.len(), arguments, operands)?;
				}
			}
			self.checkpoint(step.scalars.start)?;
			// Builtin conversions here are implicit in the reconstructed gate.
			self.cursor = step.scalars.end;
			w.push(";\n")?;
			w.leave();
			if let Action::Quantum {
				site: Site::Edited(edit),
				..
			} = &step.action
			{
				let items = body
					.instructions
					.get(edit.start..)
					.and_then(|items| items.get(..edit.emissions.len()))
					.ok_or_else(missing)?;
				for item in items {
					let (actual, tail) = wires
						.split_at_checked(item.linear_operands.len())
						.ok_or_else(missing)?;
					self.defs.operation(w, item, actual, self)?;
					wires = tail;
				}
			}
		}
		self.finish()
	}
	// A source power of one has an evaluation step even though its
	// normalized repeat matches an unmodified operation. Keep detached
	// unit factors in the prefix, including before a failing barrier.
	fn unit_powers(
		&self,
		w: &mut Writer<'_>,
		end: usize,
		arguments: &[ValueId],
		operands: &[Place],
	) -> Result<()> {
		let inputs = self
			.instructions
			.get(self.cursor..end)
			.ok_or_else(missing)?;
		let mut units = std::collections::HashSet::new();
		for item in inputs {
			if matches!(item.kind,K::Constant(value) if value.to_i128()==Ok(1)) {
				units.try_reserve(1).map_err(super::super::allocation)?;
				units.insert(item.results.first().ok_or_else(missing)?.id);
			} else if !units.is_empty() {
				for used in item.kind.classical_operands() {
					units.remove(&used);
				}
			}
		}
		for used in arguments
			.iter()
			.chain(operands.iter().flat_map(|p| &p.indices))
		{
			units.remove(used);
		}
		for _ in units {
			w.enter()?;
			w.push("pow(1) @ ")?;
			w.leave();
		}
		Ok(())
	}
	fn target(
		&mut self,
		w: &mut Writer<'_>,
		target: Target,
		controls: usize,
		arguments: &[ValueId],
		operands: &[Place],
	) -> Result<()> {
		let (signs, wires) = match target {
			Target::Gate(gate) => {
				w.push(gate.definition().name)?;
				(&[][..], operands)
			}
			Target::Call(id) => {
				w.name(self.defs.name(id)?)?;
				let n = operands.len().checked_sub(controls).ok_or_else(missing)?;
				let (wires, signs) = operands.split_at_checked(n).ok_or_else(missing)?;
				(signs, wires)
			}
		};
		w.push("(")?;
		for (i, &id) in arguments.iter().enumerate() {
			if i != 0 {
				w.push(", ")?;
			}
			self.argument(w, id)?;
		}
		w.push(")")?;
		// A child stores explicit controls at the end. Reconstruct
		// source order and retain all index checks.
		self.places(w, signs, wires)?;
		Ok(())
	}
	fn places(&mut self, w: &mut Writer<'_>, first: &[Place], rest: &[Place]) -> Result<()> {
		for (i, p) in first.iter().chain(rest).enumerate() {
			w.push(if i == 0 { " " } else { ", " })?;
			w.push(&format!(
				"quest_{}_q{}",
				self.defs.namespace,
				p.slot.index()
			))?;
			for &index in &p.indices {
				w.push("[")?;
				self.value(w, index)?;
				w.push("]")?;
			}
		}
		Ok(())
	}
	fn list(&mut self, w: &mut Writer<'_>, ids: &[ValueId]) -> Result<()> {
		for (i, &id) in ids.iter().enumerate() {
			if i != 0 {
				w.push(", ")?;
			}
			self.value(w, id)?;
		}
		Ok(())
	}
	// Gate operands use the language's implicit radians conversion. An
	// explicit float cast would reject angle and bit values on reimport.
	pub fn argument(&mut self, w: &mut Writer<'_>, id: ValueId) -> Result<()> {
		let pos = *self.positions.get(&id).ok_or_else(missing)?;
		let item = self.instructions.get(pos).ok_or_else(missing)?;
		if let K::GateParameter { value } = item.kind {
			self.value(w, value)?;
			return self.checked(pos);
		}
		self.value(w, id)
	}
	fn checked(&mut self, pos: usize) -> Result<()> {
		if pos >= self.cursor {
			self.checkpoint(pos)?;
			self.cursor = pos.saturating_add(1);
		}
		Ok(())
	}
	fn value(&mut self, w: &mut Writer<'_>, id: ValueId) -> Result<()> {
		w.enter()?;
		let pos = *self.positions.get(&id).ok_or_else(missing)?;
		let item = self.instructions.get(pos).ok_or_else(missing)?;
		match &item.kind {
			K::Constant(value) => w.literal(*value)?,
			K::Capture { index, .. } => w.literal(
				*self
					.defs
					.source
					.verified()
					.captures()
					.scalars
					.get(*index)
					.ok_or_else(missing)?,
			)?,
			K::Load { place, .. } if place.indices.is_empty() => w.push(&format!(
				"quest_{}_a{}",
				self.defs.namespace,
				place.slot.index()
			))?,
			K::Unary { operator, value } => {
				w.push(match operator {
					UnaryOperator::Negate => "(-(",
					UnaryOperator::Positive => "(+(",
					UnaryOperator::Not => "(!(",
					UnaryOperator::Complement => "(~(",
				})?;
				self.value(w, *value)?;
				w.push("))")?;
			}
			K::Binary {
				operator,
				left,
				right,
			} => {
				if matches!(operator, BinaryOperator::And | BinaryOperator::Or) {
					return Err(self.refused());
				}
				w.push("(")?;
				self.value(w, *left)?;
				w.push(" ")?;
				w.push(super::super::binary(*operator))?;
				w.push(" ")?;
				self.value(w, *right)?;
				w.push(")")?;
			}
			K::Builtin { name, arguments } => {
				if self.defs.caller_functions.contains(name.as_str()) {
					return Err(unsupported(&format!(
						"routine {} uses builtin {name} shadowed by a caller declaration",
						self.name
					)));
				}
				w.name(name)?;
				w.push("(")?;
				self.list(w, arguments)?;
				w.push(")")?;
			}
			K::Cast { value, ty } => {
				w.scalar_type(*ty)?;
				w.push("(")?;
				self.value(w, *value)?;
				w.push(")")?;
			}

			K::Array { values } => {
				w.push("{")?;
				self.list(w, values)?;
				w.push("}")?;
			}
			K::Index { value, index } => {
				self.value(w, *value)?;
				w.push("[")?;
				self.value(w, *index)?;
				w.push("]")?;
			}
			_ => return Err(self.refused()),
		}
		if !matches!(
			item.kind,
			K::Constant(_) | K::Capture { .. } | K::Load { .. } | K::Array { .. }
		) {
			self.checked(pos)?;
		}
		w.leave();
		Ok(())
	}
}

impl Writer<'_> {
	fn scalar_type(&mut self, ty: ScalarType) -> Result<()> {
		self.push(match ty {
			ScalarType::Float(FloatWidth::F32) => "float[32]",
			ScalarType::Float(FloatWidth::F64) => "float[64]",
			ScalarType::Bool => "bool",
			ScalarType::Bit(_) => "bit",
			ScalarType::Int(_) => "int",
			ScalarType::Uint(_) => "uint",
			ScalarType::Angle(_) => "angle",
		})?;
		if let Some(width) = ty.width() {
			self.push(&format!("[{}]", width.value()))?;
		}
		Ok(())
	}
	pub(in crate::qasm::export) fn literal(&mut self, value: ScalarValue) -> Result<()> {
		match value.ty() {
			ScalarType::Bool => self.push(if value.to_bool().map_err(|_| missing())? {
				"true"
			} else {
				"false"
			}),
			ScalarType::Float(width) => {
				if width == FloatWidth::F32 {
					self.push("float[32](")?;
				}
				self.radians(value.to_f64().map_err(|_| missing())?)?;
				if width == FloatWidth::F32 {
					self.push(")")?;
				}
				Ok(())
			}
			ty => {
				let width = usize::from(ty.width().ok_or_else(missing)?.value());
				let bits = value.raw_bits().map_err(|_| missing())?;
				self.scalar_type(ty)?;
				self.push(&format!("(\"{bits:0width$b}\")"))
			}
		}
	}
}
