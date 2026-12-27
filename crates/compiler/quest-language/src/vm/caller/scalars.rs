//! One cell per binding definition. Calls are acyclic and a scalar belongs
//! to just one definition, so a child cannot overwrite its caller's cells.
use super::{Instruction, Result, RuntimeCause};
use crate::{
	classical::{FloatWidth, ScalarValue, ValueError},
	ssa::{
		InstructionKind as K, RoutineAngle, RoutineBody, RoutineProgram, SlotId, Type, ValueId,
		VerifiedRoutineProgram,
	},
};

#[derive(Clone, Copy)]
enum Value<'a> {
	Scalar(ScalarValue),
	// Array literals are immutable. Index the original constituent IDs
	// instead of allocating or copying nested vectors per occurrence.
	Array(&'a [ValueId]),
}

#[derive(Clone, Copy)]
pub(super) enum Evaluation {
	Check,
	Replay,
}

pub(super) struct Scalars<'a> {
	program: &'a VerifiedRoutineProgram,
	slots: Vec<Option<ScalarValue>>,
	values: Vec<(ValueId, Option<Value<'a>>)>,
}

fn definitions(table: &RoutineProgram) -> impl Iterator<Item = ValueId> + Clone {
	table
		.routines
		.iter()
		.filter_map(|row| match &row.body {
			RoutineBody::Coherent(body) => body.bindings,
			RoutineBody::ControlFlow { .. } => None,
		})
		.filter_map(|block| table.blocks.get(block.index()))
		.flat_map(|block| &block.instructions)
		.flat_map(|item| item.results.iter().map(|value| value.id))
}

pub(super) fn formals(table: &RoutineProgram, slots: &[SlotId]) -> impl Iterator<Item = SlotId> {
	slots.iter().copied().filter(|id| {
		table
			.slots
			.get(id.index())
			.is_some_and(|slot| matches!(slot.ty, Type::Scalar(_)))
	})
}

impl<'a> Scalars<'a> {
	pub(super) fn bytes(table: &RoutineProgram, limit: usize) -> Option<usize> {
		table
			.slots
			.len()
			.checked_mul(size_of::<Option<ScalarValue>>())?
			.checked_add(
				definitions(table)
					.count()
					.checked_mul(size_of::<(ValueId, Option<Value<'a>>)>())?,
			)?
			.checked_add(angle_storage(table, limit)?)
	}
	pub(super) fn new<E>(program: &'a VerifiedRoutineProgram) -> Result<Self, E> {
		let table = program.program();
		let mut slots = Vec::new();
		slots
			.try_reserve_exact(table.slots.len())
			.map_err(|_| RuntimeCause::Allocation)?;
		slots.resize(table.slots.len(), None);
		let mut values = Vec::new();
		values
			.try_reserve_exact(definitions(table).count())
			.map_err(|_| RuntimeCause::Allocation)?;
		values.extend(definitions(table).map(|id| (id, None)));
		values.sort_unstable_by_key(|(id, _)| *id);
		Ok(Self {
			program,
			slots,
			values,
		})
	}
	fn position<E>(&self, id: ValueId) -> Result<usize, E> {
		self.values
			.binary_search_by_key(&id, |(id, _)| *id)
			.map_err(|_| RuntimeCause::InvalidVerifiedProgram("caller value"))
	}
	fn get<E>(&self, id: ValueId) -> Result<Value<'a>, E> {
		self.values
			.get(self.position(id)?)
			.and_then(|(_, value)| *value)
			.ok_or(RuntimeCause::InvalidVerifiedProgram(
				"undefined caller value",
			))
	}
	fn scalar<E>(&self, id: ValueId) -> Result<ScalarValue, E> {
		match self.get(id)? {
			Value::Scalar(value) => Ok(value),
			Value::Array(_) => Err(RuntimeCause::InvalidVerifiedProgram("expected scalar")),
		}
	}
	fn store<E>(&mut self, id: ValueId, value: Value<'a>) -> Result<(), E> {
		let index = self.position(id)?;
		self.values
			.get_mut(index)
			.ok_or(RuntimeCause::InvalidVerifiedProgram(
				"scalar result position",
			))?
			.1 = Some(value);
		Ok(())
	}
	pub(super) fn assign<E>(&mut self, id: SlotId, radians: f64) -> Result<(), E> {
		let value = ScalarValue::floating(FloatWidth::F64, radians).map_err(RuntimeCause::Value)?;
		*self
			.slots
			.get_mut(id.index())
			.ok_or(RuntimeCause::InvalidVerifiedProgram("angle slot"))? = Some(value);
		Ok(())
	}

	pub(super) fn angle<E>(&self, angle: &RoutineAngle, mode: Evaluation) -> Result<f64, E> {
		match angle {
			RoutineAngle::Value(id) => self.scalar(*id)?.to_f64().map_err(RuntimeCause::Value),
			RoutineAngle::Bound { radians, .. } => Ok(*radians),
			RoutineAngle::Expression(expression) => {
				let read = |id: crate::ParameterId| {
					if id.owner() != self.program.program().angle_owner {
						return None;
					}
					self.slots.get(id.index()).copied().flatten()?.to_f64().ok()
				};
				match mode {
					Evaluation::Check => expression.bind_target(&read).map(|(value, _)| value),
					Evaluation::Replay => expression.recompute(&read),
				}
				.map_err(|error| angle_failure(&error))
			}
		}
	}

	pub(super) fn bounds<E>(&self, operands: &[crate::ssa::Place]) -> Result<(), E> {
		// Every gate formal has width one, even for a broadcast call.
		for operand in operands {
			for &index in &operand.indices {
				self.scalar(index)?
					.to_index(1)
					.map_err(RuntimeCause::Value)?;
			}
		}
		Ok(())
	}

	pub(super) fn evaluate<E>(&mut self, item: &'a Instruction) -> Result<(), E> {
		let id = item
			.results
			.first()
			.ok_or(RuntimeCause::InvalidVerifiedProgram(
				"missing scalar result",
			))?
			.id;
		let result = match &item.kind {
			K::Unary { operator, value } => self
				.scalar(*value)?
				.unary(*operator)
				.map_err(RuntimeCause::Value)?,
			K::Array { values } => return self.store(id, Value::Array(values)),
			K::Index { value, index } => {
				let index = self.scalar(*index)?;
				match self.get(*value)? {
					Value::Array(values) => {
						let offset = index.to_index(values.len()).map_err(RuntimeCause::Value)?;
						let source = values
							.get(offset)
							.ok_or(RuntimeCause::InvalidVerifiedProgram("array binding"))?;
						return self.store(id, self.get(*source)?);
					}
					Value::Scalar(bits) => {
						use super::super::{ClassicalValue, RuntimeValue, index_runtime_value};
						let value = RuntimeValue::Classical(ClassicalValue::Scalar(bits));
						let bit = index_runtime_value(&value, &index)?.into_classical();
						bit.as_ref()
							.and_then(ClassicalValue::as_scalar)
							.copied()
							.ok_or(RuntimeCause::InvalidVerifiedProgram("bit binding"))?
					}
				}
			}
			K::GateParameter { value } => {
				let radians = self.scalar(*value)?.to_f64().map_err(RuntimeCause::Value)?;
				ScalarValue::floating(FloatWidth::F64, radians).map_err(RuntimeCause::Value)?
			}
			K::RangeAdvance { current, step, end } => {
				let (successor, more) = super::super::runtime::advance(
					self.scalar(*current)?,
					self.scalar(*step)?,
					self.scalar(*end)?,
				)?;
				let flag = item
					.results
					.get(1)
					.ok_or(RuntimeCause::InvalidVerifiedProgram("missing range result"))?;
				self.store(flag.id, Value::Scalar(more))?;
				successor
			}
			K::Constant(value) => *value,
			K::Capture { index, .. } => *self
				.program
				.captures()
				.scalars
				.get(*index)
				.ok_or(RuntimeCause::MissingCapture(*index))?,
			K::Load { place, .. } => self
				.slots
				.get(place.slot.index())
				.copied()
				.flatten()
				.ok_or(RuntimeCause::Uninitialized)?,
			K::Cast { value, ty } => self
				.scalar(*value)?
				.cast(*ty)
				.map_err(RuntimeCause::Value)?,
			K::Builtin { name, arguments } => match arguments.as_slice() {
				[arg] => ScalarValue::function(name, &[self.scalar(*arg)?]),
				[a, b] => ScalarValue::function(name, &[self.scalar(*a)?, self.scalar(*b)?]),
				_ => return Err(RuntimeCause::InvalidVerifiedProgram("builtin arity")),
			}
			.map_err(RuntimeCause::Value)?,
			K::Binary {
				operator,
				left,
				right,
			} => self
				.scalar(*left)?
				.binary(*operator, &self.scalar(*right)?)
				.map_err(RuntimeCause::Value)?,
			_ => {
				return Err(RuntimeCause::InvalidVerifiedProgram(
					"unsupported caller operation",
				));
			}
		};
		self.store(id, Value::Scalar(result))
	}
}

const fn angle_failure<E>(error: &crate::angle::Error) -> RuntimeCause<E> {
	use crate::{
		angle::Error,
		symbolic::{Error as Exact, ExactError},
	};
	match error {
		Error::NonFinite => RuntimeCause::Value(ValueError::NonFinite),
		Error::Symbolic(Exact::Exact(ExactError::StorageLimit)) => RuntimeCause::StorageLimit,
		Error::Budget(_) | Error::Symbolic(_) => RuntimeCause::StepLimit,
		_ => RuntimeCause::InvalidVerifiedProgram("invalid angle binding"),
	}
}

// One expression is live at a time. Admit the source traversal before
// requesting its heap size. Allow the same four source copies and 256 KiB
// of exact conversion scratch as capture verification, plus transient
// symbol maps, dyadic rationals and substitution entries per source node.
fn angle_storage(table: &RoutineProgram, limit: usize) -> Option<usize> {
	let mut peak = 0usize;
	for row in &table.routines {
		let RoutineBody::Coherent(body) = &row.body else {
			continue;
		};
		for angle in sources(body) {
			let RoutineAngle::Expression(expression) = angle else {
				continue;
			};
			if !expression.is_exact() {
				continue;
			}
			let nodes = usize::try_from(expression.equivalence_work_estimate().ok()?).ok()?;
			let scratch = nodes.checked_mul(4096)?.checked_add(256 * 1024)?;
			if scratch > limit {
				return None;
			}
			let heap = expression.retained_bytes().ok()?;
			peak = peak.max(scratch.checked_add(heap.checked_mul(4)?)?);
		}
	}
	Some(peak)
}

fn sources(body: &crate::ssa::CoherentBody) -> impl Iterator<Item = &RoutineAngle> {
	let arguments = body.instructions.iter().flat_map(|item| {
		let angles = match &item.operation {
			super::Op::Gate { angles, .. } => angles.as_slice(),
			_ => &[],
		};
		angles
			.iter()
			.chain(item.operation.bindings().flat_map(|child| &child.angles))
	});
	body.phase.iter().map(|term| &term.angle).chain(arguments)
}

// Estimate finite-call layout work before traversing an expression's
// allocation graph. Sizing itself uses the cached source node count.
pub(in crate::vm) fn sizing(
	table: &RoutineProgram,
	limit: usize,
) -> crate::quantum::Result<(usize, usize)> {
	use crate::quantum::Error;
	let mut remaining = limit;
	let mut scratch = 0;
	for row in &table.routines {
		let RoutineBody::Coherent(body) = &row.body else {
			continue;
		};
		remaining = remaining
			.checked_sub(body.instructions.len())
			.ok_or(Error::WorkLimit)?;
		if let Some(block) = body.bindings.and_then(|id| table.blocks.get(id.index())) {
			remaining = remaining
				.checked_sub(block.instructions.len())
				.ok_or(Error::WorkLimit)?;
			for item in &block.instructions {
				remaining = remaining
					.checked_sub(item.results.len())
					.ok_or(Error::WorkLimit)?;
			}
		}
		for angle in sources(body) {
			remaining = remaining.checked_sub(1).ok_or(Error::WorkLimit)?;
			if let RoutineAngle::Expression(expression) = angle
				&& expression.is_exact()
			{
				let nodes = usize::try_from(expression.equivalence_work_estimate()?)
					.map_err(|_| Error::WorkLimit)?;
				remaining = remaining.checked_sub(nodes).ok_or(Error::WorkLimit)?;
				scratch = scratch.max(nodes.max(2).checked_mul(512).ok_or(Error::StorageLimit)?);
			}
		}
	}
	Ok((limit.saturating_sub(remaining), scratch))
}
