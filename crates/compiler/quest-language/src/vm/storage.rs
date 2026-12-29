//! Runtime storage admission, typed values, and checked reference aliases.
//! Storage estimates and execution share these shape calculations.
use super::runtime::Span;
use super::{Address, Binding, ClassicalValue, Frame, RunOutput, RuntimeCause, RuntimeValue};
use crate::{
	classical::{ScalarType, ScalarValue, ValueError, Width},
	ssa::{self, Interface, SlotId, Type, ValueId},
};
use RuntimeCause::InvalidVerifiedProgram as invalid;
pub(super) fn output_storage_inner<R>(slots: &[ssa::Slot<R>]) -> Option<usize> {
	// A full B-tree node per entry overcounts sparse nodes and internal edges.
	const NODE: usize =
		16 * (size_of::<String>() + size_of::<ClassicalValue>() + size_of::<usize>());
	slots
		.iter()
		.filter(|slot| slot.interface == Interface::Output)
		.try_fold(size_of::<RunOutput>(), |total, slot| {
			total
				.checked_add(NODE)?
				.checked_add(slot.name.len())?
				.checked_add(type_bytes(&slot.ty)?)
		})
}
pub(super) fn type_bytes(ty: &Type) -> Option<usize> {
	match ty {
		Type::Scalar(scalar) => Some(scalar.storage_bytes()),
		Type::Array {
			dimensions,
			element: _,
		} => dimensions
			.iter()
			.try_fold((0usize, 1usize), |(total, parents), dimension| {
				let items = parents.checked_mul(*dimension)?;
				let bytes = items.checked_mul(size_of::<ClassicalValue>())?;
				Some((total.checked_add(bytes)?, items))
			})
			.map(|(total, _)| total),
		Type::Qubit(count) => count.checked_mul(size_of::<usize>()),
		Type::Memory => Some(1),
		Type::Void => Some(0),
	}
}

pub(super) fn bits<E>(width: Width, raw: u64) -> Result<ScalarValue, RuntimeCause<E>> {
	ScalarValue::unsigned(width, raw)
		.and_then(|n| n.cast(ScalarType::Bit(width)))
		.map_err(RuntimeCause::Value)
}

fn zero<E>(ty: ScalarType) -> Result<ScalarValue, RuntimeCause<E>> {
	match ty {
		ScalarType::Bool => Ok(ScalarValue::boolean(false)),
		ScalarType::Bit(width) => return bits(width, 0),
		ScalarType::Int(width) => ScalarValue::signed(width, 0),
		ScalarType::Uint(width) => ScalarValue::unsigned(width, 0),
		ScalarType::Angle(width) => ScalarValue::angle_bits(width, 0),
		ScalarType::Float(width) => ScalarValue::floating(width, 0.0),
	}
	.map_err(RuntimeCause::Value)
}

pub(super) fn classical_matches(value: &ClassicalValue, ty: &Type) -> bool {
	match (value, ty) {
		(ClassicalValue::Scalar(value), Type::Scalar(ty)) => value.ty() == *ty,
		(
			ClassicalValue::Array(values),
			Type::Array {
				element,
				dimensions,
			},
		) => dimensions.split_first().is_some_and(|(length, remaining)| {
			*length == values.len()
				&& values
					.iter()
					.all(|value| classical_array_element_matches(value, *element, remaining))
		}),
		_ => false,
	}
}

pub(super) fn classical_array_element_matches(
	mut value: &ClassicalValue,
	element: ScalarType,
	mut remaining: &[usize],
) -> bool {
	while let Some((&length, tail)) = remaining.split_first() {
		let ClassicalValue::Array(items) = value else {
			return false;
		};
		if items.len() != length {
			return false;
		}
		if let [only] = items.as_slice() {
			value = only;
			remaining = tail;
		} else {
			return items
				.iter()
				.all(|v| classical_array_element_matches(v, element, tail));
		}
	}
	matches!(value, ClassicalValue::Scalar(s) if s.ty() == element)
}
type Checked<T, E> = Result<T, RuntimeCause<E>>;
use RuntimeValue::{Array, Memory, Scalar, Vacant};

fn copy<E>(data: &mut [ScalarValue], span: Span, source: RuntimeValue) -> Checked<RuntimeValue, E> {
	match source {
		Array(from) if from.len == span.len => {
			if from.start != span.start {
				data.copy_within(from.range(), span.start);
			}
			Ok(Array(span))
		}
		Scalar(_) | Memory => Ok(source),
		Vacant(_) | Array(_) => Err(invalid("classical copy")),
	}
}

pub(super) fn set_value<E>(frame: &mut Frame, id: ValueId, value: RuntimeValue) -> Checked<(), E> {
	let index = frame.value_index(id)?;
	let destination = frame.values.get_mut(index).ok_or(invalid("value index"))?;
	*destination = copy(&mut frame.data, destination.span(), value)?;
	Ok(())
}

pub(super) fn get_value<E>(frame: &Frame, id: ValueId) -> Checked<RuntimeValue, E> {
	frame
		.values
		.get(frame.value_index(id)?)
		.copied()
		.filter(|v| !matches!(v, Vacant(_)))
		.ok_or(invalid("undefined SSA value"))
}

pub(super) fn scalar_value<E>(frame: &Frame, id: ValueId) -> Checked<ScalarValue, E> {
	let Scalar(value) = get_value(frame, id)? else {
		return Err(invalid("SSA value is not scalar"));
	};
	Ok(value)
}

impl Frame {
	pub fn span<E>(&self, id: ValueId) -> Checked<Span, E> {
		Ok(self
			.values
			.get(self.value_index(id)?)
			.ok_or(invalid("value index"))?
			.span())
	}

	/// Save every operand before a self-edge can overwrite any source.
	pub fn stage<E>(&mut self, edge: &ssa::Edge) -> Checked<(), E> {
		self.pending.clear();
		let mut start = self.edge_start;
		for &id in &edge.arguments {
			let value = get_value(self, id)?;
			let span = Span {
				start,
				len: value.span().len,
			};
			self.pending.push(copy(&mut self.data, span, value)?);
			start = span.range().end;
		}
		Ok(())
	}

	pub fn arguments<E>(&mut self, arguments: &[ssa::Value]) -> Checked<(), E> {
		for (index, arg) in arguments.iter().enumerate() {
			let value = self
				.pending
				.get(index)
				.copied()
				.ok_or(invalid("missing argument"))?;
			set_value(self, arg.id, value)?;
		}
		Ok(())
	}

	pub fn literal<E>(&mut self, span: Span, items: &[ValueId]) -> Checked<RuntimeValue, E> {
		let stride = span
			.len
			.checked_div(items.len())
			.ok_or(invalid("array shape"))?;
		for (i, &id) in items.iter().enumerate() {
			let value = get_value(self, id)?;
			self.put(span.child(i, stride), value)?;
		}
		Ok(Array(span))
	}

	fn put<E>(&mut self, span: Span, value: RuntimeValue) -> Checked<(), E> {
		if let Scalar(scalar) = value {
			*self
				.data
				.get_mut(span.start)
				.ok_or(invalid("array element"))? = scalar;
		} else {
			copy(&mut self.data, span, value)?;
		}
		Ok(())
	}

	fn at<E>(&self, span: Span, array: bool) -> Checked<RuntimeValue, E> {
		if array {
			Ok(Array(span))
		} else {
			self.data
				.get(span.start)
				.copied()
				.map(Scalar)
				.ok_or(invalid("array element"))
		}
	}

	pub fn index<E>(
		&self,
		value: RuntimeValue,
		index: ScalarValue,
		destination: Span,
	) -> Checked<RuntimeValue, E> {
		match value {
			Scalar(value) => Ok(Scalar(index_bit(value, index)?)),
			Array(span) => {
				let stride = destination.len.max(1);
				let length = span.len.checked_div(stride).ok_or(invalid("index shape"))?;
				let i = index.to_index(length).map_err(RuntimeCause::Value)?;
				self.at(span.child(i, stride), destination.len != 0)
			}
			_ => Err(invalid("indexed non-collection value")),
		}
	}

	pub fn bind<E>(&mut self, id: SlotId, value: ValueId) -> Checked<(), E> {
		let value = get_value(self, value)?;
		let Binding::Owned(target) = self.slots.get_mut(id.index()).ok_or(invalid("parameter"))?
		else {
			return Err(invalid("value parameter"));
		};
		*target = copy(&mut self.data, target.span(), value)?;
		Ok(())
	}

	fn root<E>(&self, index: usize) -> Checked<RuntimeValue, E> {
		let Some(Binding::Owned(value)) = self.slots.get(index) else {
			return Err(invalid("slot root"));
		};
		if matches!(value, Vacant(_)) {
			return Err(RuntimeCause::Uninitialized);
		}
		Ok(*value)
	}

	pub fn address<E>(&self, place: &ssa::Place, ty: &Type) -> Checked<Address, E> {
		let mut address = match self
			.slots
			.get(place.slot.index())
			.ok_or(invalid("missing place binding"))?
		{
			Binding::Reference(address) => *address,
			Binding::Owned(value) => Address {
				root: place.slot.index(),
				span: value.span(),
				array: matches!(ty, Type::Array { .. }),
				indexed: false,
				bit: None,
				repeated_bit: false,
			},
		};
		let (mut axes, element) = match ty {
			Type::Array {
				dimensions,
				element,
			} => (dimensions.as_slice(), *element),
			Type::Scalar(scalar) => (&[][..], *scalar),
			_ => return Err(invalid("classical place")),
		};
		for &id in &place.indices {
			address.indexed = true;
			let index = scalar_value(self, id)?;
			if let Some((&length, tail)) = axes.split_first() {
				let i = index.to_index(length).map_err(RuntimeCause::Value)?;
				let len = address
					.span
					.len
					.checked_div(length)
					.ok_or(invalid("array shape"))?;
				address.span = address.span.child(i, len);
				address.array = !tail.is_empty();
				axes = tail;
			} else if address.bit.is_some() {
				index.to_index(1).map_err(RuntimeCause::Value)?;
				address.repeated_bit = true;
			} else {
				address.bit = Some(bit_index(element, index)?);
			}
		}
		Ok(address)
	}

	pub fn read<E>(&self, address: Address) -> Checked<RuntimeValue, E> {
		let value = match self.root(address.root)? {
			Array(_) => self.at(address.span, address.array)?,
			value => value,
		};
		if let (Scalar(value), Some(bit)) = (value, address.bit) {
			return Ok(Scalar(read_bit(value, bit)?));
		}
		Ok(value)
	}

	pub fn write<E>(
		&mut self,
		address: Address,
		value: RuntimeValue,
		initializing: bool,
	) -> Checked<(), E> {
		if !address.indexed {
			let Binding::Owned(root) = self
				.slots
				.get_mut(address.root)
				.ok_or(invalid("slot root"))?
			else {
				return Err(invalid("slot binding"));
			};
			match (matches!(root, Vacant(_)), initializing) {
				(false, true) => return Err(RuntimeCause::Alias),
				(true, false) => return Err(RuntimeCause::Uninitialized),
				_ => {}
			}
			*root = copy(&mut self.data, root.span(), value)?;
			return Ok(());
		}
		let root = self.root(address.root)?;
		if address.repeated_bit {
			return Err(invalid("indexed assignment target"));
		}
		let value = if let Some(bit) = address.bit {
			let current = match root {
				Array(_) => self.at(address.span, false)?,
				v => v,
			};
			let (Scalar(current), Scalar(set)) = (current, value) else {
				return Err(invalid("bit assignment type"));
			};
			let mask = 1u64
				.checked_shl(u32::from(bit))
				.ok_or(RuntimeCause::Value(ValueError::Overflow))?;
			let raw = current.raw_bits().map_err(RuntimeCause::Value)?;
			let raw = if set.raw_bits().map_err(RuntimeCause::Value)? == 0 {
				raw & !mask
			} else {
				raw | mask
			};
			let width = current.ty().width().ok_or(invalid("bit width"))?;
			Scalar(bits(width, raw)?)
		} else {
			value
		};
		if matches!(root, Array(_)) {
			self.put(address.span, value)
		} else {
			*self
				.slots
				.get_mut(address.root)
				.ok_or(invalid("slot root"))? = Binding::Owned(value);
			Ok(())
		}
	}

	pub fn initialize<E>(
		&mut self,
		id: SlotId,
		ty: &Type,
		input: Option<&ClassicalValue>,
	) -> Checked<(), E> {
		let Binding::Owned(root) = self
			.slots
			.get_mut(id.index())
			.ok_or(invalid("slot binding"))?
		else {
			return Err(invalid("initialization"));
		};
		let Vacant(span) = *root else {
			return Err(RuntimeCause::Alias);
		};
		*root = match ty {
			Type::Array { element, .. } => {
				let data = self
					.data
					.get_mut(span.range())
					.ok_or(invalid("slot storage"))?;
				if let Some(value) = input {
					assign(data, value)?;
				} else {
					data.fill(zero(*element)?);
				}
				Array(span)
			}
			Type::Scalar(ty) => Scalar(match input {
				Some(ClassicalValue::Scalar(value)) => *value,
				None => zero(*ty)?,
				_ => return Err(invalid("scalar input")),
			}),
			_ => return Err(invalid("AllocateArray type")),
		};
		Ok(())
	}

	pub fn output<E>(&self, id: SlotId, ty: &Type) -> Checked<ClassicalValue, E> {
		match (self.root(id.index())?, ty) {
			(Scalar(value), _) => Ok(ClassicalValue::Scalar(value)),
			(Array(span), Type::Array { dimensions, .. }) => {
				let data = self
					.data
					.get(span.range())
					.ok_or(invalid("output storage"))?;
				owned(data, dimensions)
			}
			_ => Err(invalid("output is not classical")),
		}
	}
}

fn bit_index<E>(ty: ScalarType, index: ScalarValue) -> Checked<u8, E> {
	let ScalarType::Bit(width) = ty else {
		return Err(invalid("indexed non-collection"));
	};
	let index = index
		.to_index(usize::from(width.value()))
		.map_err(RuntimeCause::Value)?;
	u8::try_from(index).map_err(|_| RuntimeCause::Value(ValueError::Overflow))
}

fn read_bit<E>(value: ScalarValue, bit: u8) -> Checked<ScalarValue, E> {
	let raw = value
		.raw_bits()
		.map_err(RuntimeCause::Value)?
		.checked_shr(u32::from(bit))
		.unwrap_or(0);
	bits(Width::new(1).map_err(RuntimeCause::Value)?, raw & 1)
}

pub(super) fn index_bit<E>(value: ScalarValue, index: ScalarValue) -> Checked<ScalarValue, E> {
	read_bit(value, bit_index(value.ty(), index)?)
}

pub(super) const fn addresses_overlap(left: &Address, right: &Address) -> bool {
	left.root == right.root
		&& left.span.start < right.span.range().end
		&& right.span.start < left.span.range().end
}

// Skip singleton dimensions iteratively. Every other axis at least
// doubles the verified element count, bounding recursive depth by usize::BITS.
fn assign<E>(data: &mut [ScalarValue], mut value: &ClassicalValue) -> Checked<(), E> {
	while let ClassicalValue::Array(items) = value {
		if let [only] = items.as_slice() {
			value = only;
			continue;
		}
		let width = data
			.len()
			.checked_div(items.len())
			.ok_or(invalid("input shape"))?;
		for (values, item) in data.chunks_exact_mut(width).zip(items) {
			assign(values, item)?;
		}
		return Ok(());
	}
	let ClassicalValue::Scalar(value) = value else {
		return Err(invalid("input element"));
	};
	*data.first_mut().ok_or(invalid("input shape"))? = *value;
	Ok(())
}

fn owned<E>(data: &[ScalarValue], shape: &[usize]) -> Checked<ClassicalValue, E> {
	let depth = shape.iter().take_while(|&&n| n == 1).count();
	let mut value = match shape.get(depth..).and_then(<[_]>::split_first) {
		Some((&length, tail)) => {
			let width = data
				.len()
				.checked_div(length)
				.ok_or(invalid("output shape"))?;
			let mut items = super::execution::storage::reserve(length)?;
			for row in data.chunks_exact(width) {
				items.push(owned(row, tail)?);
			}
			ClassicalValue::Array(items)
		}
		None => ClassicalValue::Scalar(*data.first().ok_or(invalid("output element"))?),
	};
	for _ in 0..depth {
		value = ClassicalValue::Array(vec![value]);
	}
	Ok(value)
}
