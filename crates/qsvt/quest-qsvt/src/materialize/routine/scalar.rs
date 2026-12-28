//! Independent evaluation of the caller's scalar SSA. A cell for an
//! array refers to its original literal, even after nested selection.
use super::{Error, Result, RoutineDefinition};
use quest_compile::language::{
	classical::{FloatWidth, ScalarType, ScalarValue as Scalar, ValueError},
	routine::inspect::{Action, BindingBlock, ScalarInstruction, Site, Step},
	ssa::{InstructionKind as K, Place, RoutineAngle, Type, ValueId},
};

#[derive(Clone, Copy)]
pub(super) enum Cell<'a> {
	Scalar(Scalar),
	Array(&'a [ValueId]),
}

pub(super) struct Bindings<'a> {
	def: RoutineDefinition<'a>,
	parameters: Vec<(usize, f64)>,
	values: Vec<(ValueId, Option<Cell<'a>>)>,
	blocks: &'a [BindingBlock],
	steps: &'a [Step],
	through: usize,
}

impl<'a> Bindings<'a> {
	pub fn new(
		def: RoutineDefinition<'a>,
		args: impl ExactSizeIterator<Item = Result<f64>>,
	) -> Result<Self> {
		let mut parameters = Vec::with_capacity(args.len());
		let names = def.parameters().iter().filter(|id| {
			def.slot(**id)
				.is_some_and(|slot| matches!(slot.ty, Type::Scalar(_)))
		});
		for (slot, arg) in names.zip(args) {
			parameters.push((slot.index(), arg?));
		}
		parameters.sort_unstable_by_key(|p| p.0);
		let size = def
			.bindings()
			.iter()
			.try_fold(0usize, |count, item| count.checked_add(item.results.len()))
			.ok_or(Error::Budget("binding values"))?;
		let mut values = Vec::with_capacity(size);
		for item in def.bindings() {
			values.extend(item.results.iter().map(|v| (v.id, None)));
		}
		values.sort_unstable_by_key(|p| p.0);
		let mut result = Self {
			def,
			parameters,
			values,
			blocks: def.checkpoints().unwrap_or_default(),
			steps: &[],
			through: 0,
		};
		if def.checkpoints().is_none() {
			for item in def.bindings() {
				result.evaluate(item).map_err(|e| e.located(item.span))?;
			}
		}
		Ok(result)
	}

	fn value(&self, id: ValueId) -> Result<Cell<'a>> {
		self.values
			.binary_search_by_key(&id, |v| v.0)
			.ok()
			.and_then(|k| self.values.get(k))
			.and_then(|v| v.1)
			.ok_or_else(|| Error::Encoding("undefined caller value").into())
	}
	fn scalar(&self, id: ValueId) -> Result<Scalar> {
		match self.value(id)? {
			Cell::Scalar(value) => Ok(value),
			Cell::Array(_) => Err(Error::Encoding("expected a scalar").into()),
		}
	}

	fn assign(&mut self, id: ValueId, cell: Cell<'a>) -> Result<()> {
		let (_, value) = self
			.values
			.binary_search_by_key(&id, |v| v.0)
			.ok()
			.and_then(|k| self.values.get_mut(k))
			.ok_or(Error::Encoding("missing caller result"))?;
		*value = Some(cell);
		Ok(())
	}

	fn parameter(&self, index: usize) -> Result<f64> {
		self.parameters
			.binary_search_by_key(&index, |p| p.0)
			.ok()
			.and_then(|k| self.parameters.get(k))
			.map(|p| p.1)
			.ok_or_else(|| Error::Encoding("unbound angle").into())
	}

	pub fn angle(&self, angle: &RoutineAngle) -> Result<f64> {
		match angle {
			RoutineAngle::Bound { radians, .. } => Ok(*radians),
			RoutineAngle::Value(id) => Ok(self.scalar(*id)?.to_f64()?),
			RoutineAngle::Expression(expr) => {
				let mut map = std::collections::BTreeMap::new();
				for parameter in expr.parameters().map_err(Error::from)? {
					map.insert(parameter, self.parameter(parameter.index())?);
				}
				Ok(expr.evaluate(&map).map_err(Error::from)?)
			}
		}
	}

	fn index(&self, value: ValueId, index: ValueId) -> Result<Cell<'a>> {
		let index = self.scalar(index)?;
		match self.value(value)? {
			Cell::Array(elements) => {
				let offset = index.to_index(elements.len())?;
				self.value(
					*elements
						.get(offset)
						.ok_or(Error::Encoding("array element"))?,
				)
			}
			Cell::Scalar(bits) => {
				let ScalarType::Bit(width) = bits.ty() else {
					return Err(Error::Encoding("expected bits").into());
				};
				let offset = index.to_index(usize::from(width.value()))?;
				let digit = bits.raw_bits()? >> offset & 1;
				Ok(Cell::Scalar(Scalar::bitstring(if digit == 0 {
					"0"
				} else {
					"1"
				})?))
			}
		}
	}

	fn evaluate(&mut self, item: &'a ScalarInstruction) -> Result<()> {
		let first = item
			.results
			.first()
			.ok_or(Error::Encoding("scalar result"))?
			.id;
		let result = match &item.kind {
			K::Constant(v) => *v,
			K::Capture { index, .. } => self
				.def
				.scalar(*index)
				.ok_or(Error::Encoding("scalar capture"))?,
			K::Load { place, .. } => {
				Scalar::floating(FloatWidth::F64, self.parameter(place.slot.index())?)?
			}
			K::Unary { operator, value } => self.scalar(*value)?.unary(*operator)?,
			K::Binary {
				operator,
				left,
				right,
			} => self
				.scalar(*left)?
				.binary(*operator, &self.scalar(*right)?)?,
			K::Cast { value, ty } => self.scalar(*value)?.cast(*ty)?,
			K::GateParameter { value } => {
				Scalar::floating(FloatWidth::F64, self.scalar(*value)?.to_f64()?)?
			}
			K::Builtin { name, arguments } => match arguments.as_slice() {
				[a] => Scalar::function(name, &[self.scalar(*a)?])?,
				[a, b] => Scalar::function(name, &[self.scalar(*a)?, self.scalar(*b)?])?,
				_ => return Err(Error::Encoding("scalar function arity").into()),
			},
			K::Array { values } => return self.assign(first, Cell::Array(values)),
			K::Index { value, index } => return self.assign(first, self.index(*value, *index)?),
			K::RangeAdvance { current, step, end } => {
				let current = self.scalar(*current)?;
				let delta = self.scalar(*step)?.to_i128()?;
				if delta == 0 {
					return Err(Error::Encoding("range step cannot be zero").into());
				}
				let last = self.scalar(*end)?.to_i128()?;
				let next = current
					.to_i128()?
					.checked_add(delta)
					.ok_or(ValueError::Overflow)?;
				let more = if delta > 0 {
					next <= last
				} else {
					next >= last
				};
				let flag = item.results.get(1).ok_or(Error::Encoding("range flag"))?;
				self.assign(flag.id, Cell::Scalar(Scalar::boolean(more)))?;
				match (more, current.ty()) {
					(false, _) => current,
					(true, ScalarType::Int(width)) => Scalar::signed(width, next)?,
					(true, ScalarType::Uint(width)) => Scalar::unsigned(
						width,
						u64::try_from(next).map_err(|_| ValueError::Overflow)?,
					)?,
					_ => return Err(Error::Encoding("range type").into()),
				}
			}
			_ => return Err(Error::Encoding("invalid scalar operation").into()),
		};
		self.assign(first, Cell::Scalar(result))
	}

	fn bounds(&self, operands: &[Place]) -> Result<()> {
		for place in operands {
			for &index in &place.indices {
				self.scalar(index)?.to_index(1)?;
			}
		}
		Ok(())
	}

	// Stop *at* each quantum site so a nested failure wins over later
	// arithmetic in its caller. The last visit includes trailing checks.
	pub fn advance(&mut self, position: usize) -> Result<()> {
		while self.through <= position {
			let Some((step, tail)) = self.steps.split_first() else {
				let Some((block, tail)) = self.blocks.split_first() else {
					break;
				};
				self.blocks = tail;
				self.steps = &block.steps;
				continue;
			};
			self.steps = tail;
			for item in self
				.def
				.bindings()
				.get(step.scalars.clone())
				.ok_or(Error::Encoding("binding range"))?
			{
				self.evaluate(item)
					.map_err(|e| e.located(item.span.or(step.span)))?;
			}
			match &step.action {
				Action::Scalar(_) => (),
				Action::Barrier(places) => {
					self.bounds(places).map_err(|e| e.located(step.span))?;
					for (index, place) in places.iter().enumerate() {
						if places.iter().take(index).any(|p| p.slot == place.slot) {
							return Err(
								Error::Circuit(quest_compile::Error::DuplicateOperand).into()
							);
						}
					}
					return Err(Error::Encoding("barrier inside unitary gate").into());
				}
				Action::Quantum { operands, site, .. } => {
					self.bounds(operands).map_err(|e| e.located(step.span))?;
					self.through = match site {
						Site::Collision(_) => {
							return Err(
								Error::Circuit(quest_compile::Error::DuplicateOperand).into()
							);
						}
						Site::Operation(index) => index.saturating_add(1),
						Site::Phase(index) => {
							let term = self
								.def
								.body()
								.phase
								.get(*index)
								.ok_or(Error::Encoding("source phase"))?;
							self.angle(&term.angle)
								.map_err(|e| e.located(term.span.or(step.span)))?;
							self.through
						}
						Site::Edited(edit) => {
							for &id in &edit.radians {
								self.scalar(id)?
									.to_f64()
									.map_err(|e| super::Failure::Scalar {
										cause: e,
										span: step.span,
									})?;
							}
							edit.start.saturating_add(edit.emissions.len())
						}
					};
				}
			}
		}
		Ok(())
	}
}
