//! Common leaves of the routine, control flow and source records.
use super::{
	Error, Reader, Result, Writer,
	io::{Output, bytes},
};
use crate::{
	GateKind, SourceId, SourceSpan,
	quantum::ControlState,
	ssa::{
		CallModifiers, Interface, LinearId, LinearType, LinearValue, Place, RepeatCount,
		RoutineKind, RoutineProgram, Type, Value, ValueId,
	},
	syntax::{BinaryOperator, UnaryOperator},
};

// The byte values are explicit so reordering a Rust enum cannot change the format.
macro_rules! tags {
    ($vis:vis $name:ident, $ty:ident, $($variant:ident=$value:literal),+ $(,)?) => {
        impl<W:Output> Writer<'_,W> {
            $vis fn $name(&mut self,value:$ty)->Result<()> {
                self.tag(match value {$($ty::$variant=>$value,)+})
            }
        }
        impl Reader<'_> {
            $vis fn $name(&mut self)->Result<$ty> {
                match self.tag()? {
                    $($value=>Ok($ty::$variant),)+
                    _=>Err(Error::invalid(concat!("invalid stored ",stringify!($ty))))
                }
            }
        }
    };
}
tags!(pub(crate) kind, RoutineKind, Unitary = 0, Numerical = 1, Effectful = 2);
tags!(
	pub(super) interface,
	Interface,
	Local = 0,
	Input = 1,
	Output = 2,
	Parameter = 3
);
tags!(pub(crate) sign, ControlState, Zero = 0, One = 1);
tags!(
	pub(crate) unary,
	UnaryOperator,
	Negate = 0,
	Not = 1,
	Complement = 2,
	Positive = 3
);
tags!(
	pub(crate) binary,
	BinaryOperator,
	Add = 0,
	Subtract = 1,
	Multiply = 2,
	Divide = 3,
	Remainder = 4,
	Power = 5,
	ShiftLeft = 6,
	ShiftRight = 7,
	BitAnd = 8,
	BitOr = 9,
	BitXor = 10,
	And = 11,
	Or = 12,
	Equal = 13,
	NotEqual = 14,
	Less = 15,
	LessEqual = 16,
	Greater = 17,
	GreaterEqual = 18
);

impl<W: Output> Writer<'_, W> {
	pub(crate) fn list<'a, T>(
		&mut self,
		values: &'a [T],
		mut write: impl FnMut(&mut Self, &'a T) -> Result<()>,
	) -> Result<()> {
		self.count(values.len())?;
		for value in values {
			write(self, value)?;
		}
		Ok(())
	}
	pub(crate) fn flag(&mut self, value: bool) -> Result<()> {
		self.tag(u8::from(value))
	}
	pub(crate) fn optional<T>(
		&mut self,
		value: Option<T>,
		write: impl FnOnce(&mut Self, T) -> Result<()>,
	) -> Result<()> {
		self.flag(value.is_some())?;
		if let Some(value) = value {
			write(self, value)?;
		}
		Ok(())
	}
	pub(crate) fn string(&mut self, value: &str) -> Result<()> {
		self.count(value.len())?;
		self.bytes(value.as_bytes())
	}
	pub(crate) fn gate(&mut self, gate: GateKind) -> Result<()> {
		self.string(gate.definition().name)
	}
	pub(crate) fn span(&mut self, span: Option<SourceSpan>) -> Result<()> {
		self.optional(span, |w, s| {
			if let Some(comparison) = &mut w.agreement {
				let key = (w.formal_scope, s.source());
				let (ordinal, _) = w.budget.ordinal(&mut comparison.files, key)?;
				w.index(ordinal)?;
			} else {
				w.word(s.source().value())?;
			}
			w.index(s.range().start)?;
			w.index(s.range().end)
		})
	}
	pub(crate) fn indices(&mut self, values: &[usize]) -> Result<()> {
		self.list(values, |w, &n| w.index(n))
	}
	pub(super) fn ty(&mut self, ty: &Type) -> Result<()> {
		match ty {
			Type::Scalar(s) => {
				self.tag(0)?;
				self.scalar_type(*s)
			}
			Type::Array {
				element,
				dimensions,
			} => {
				self.tag(1)?;
				self.scalar_type(*element)?;
				self.indices(dimensions)
			}
			Type::Qubit(width) => {
				self.tag(2)?;
				self.index(*width)
			}
			Type::Memory => self.tag(3),
			Type::Void => self.tag(4),
		}
	}
	pub(super) fn value(&mut self, v: &Value) -> Result<()> {
		self.index(v.id.index())?;
		self.ty(&v.ty)
	}
	pub(super) fn ids(&mut self, ids: &[ValueId]) -> Result<()> {
		self.list(ids, |w, v| w.index(v.index()))
	}
	pub(super) fn place(&mut self, place: &Place) -> Result<()> {
		self.index(place.slot.index())?;
		self.ids(&place.indices)
	}
	pub(super) fn linear_ids(&mut self, ids: &[LinearId]) -> Result<()> {
		self.list(ids, |w, id| w.index(id.index()))
	}
	pub(super) fn linear(&mut self, values: &[LinearValue]) -> Result<()> {
		self.list(values, |w, v| {
			w.index(v.id.index())?;
			match &v.ty {
				LinearType::Qubit => w.tag(0),
				LinearType::Register { width, out } => {
					w.tag(1)?;
					w.index(*width)?;
					w.indices(out)
				}
				LinearType::Held { width, count } => {
					w.tag(2)?;
					w.index(*width)?;
					w.index(*count)
				}
				LinearType::Order => w.tag(3),
			}
		})
	}
	pub(super) fn modifiers<T>(
		&mut self,
		m: &CallModifiers<T>,
		repeat: impl FnOnce(&mut Self, &T) -> Result<()>,
	) -> Result<()> {
		self.list(&m.controls, |w, &sign| w.sign(sign))?;
		self.flag(m.adjoint)?;
		repeat(self, &m.repeat)
	}
	pub(super) fn fixed(&mut self, m: &CallModifiers) -> Result<()> {
		self.modifiers(m, |w, n| w.index(n.get()))
	}
}

impl<'a> Reader<'a> {
	pub(crate) fn list<T>(
		&mut self,
		minimum: usize,
		mut read: impl FnMut(&mut Self) -> Result<T>,
	) -> Result<Vec<T>> {
		let len = self.count(minimum)?;
		self.budget.reserve(bytes::<T>(len)?)?;
		let mut result = Vec::new();
		result
			.try_reserve_exact(len)
			.map_err(|_| Error::budget("stored list"))?;
		for _ in 0..len {
			result.push(read(self)?);
		}
		Ok(result)
	}
	pub(crate) fn flag(&mut self) -> Result<bool> {
		match self.tag()? {
			0 => Ok(false),
			1 => Ok(true),
			_ => Err(Error::invalid("invalid stored flag")),
		}
	}
	pub(crate) fn optional<T>(
		&mut self,
		read: impl FnOnce(&mut Self) -> Result<T>,
	) -> Result<Option<T>> {
		if self.flag()? {
			read(self).map(Some)
		} else {
			Ok(None)
		}
	}
	fn text(&mut self) -> Result<&'a str> {
		let n = self.count(1)?;
		std::str::from_utf8(self.bytes(n)?).map_err(|_| Error::invalid("invalid stored text"))
	}
	pub(crate) fn string(&mut self) -> Result<String> {
		let text = self.text()?;
		let len = text.len();
		self.budget.reserve(len)?;
		let mut s = String::new();
		s.try_reserve_exact(len)
			.map_err(|_| Error::budget("stored text"))?;
		s.push_str(text);
		Ok(s)
	}
	pub(crate) fn gate(&mut self) -> Result<GateKind> {
		let name = self.text()?;
		GateKind::lookup(name)
			.filter(|g| g.definition().name == name)
			.ok_or_else(|| Error::invalid("unknown stored gate"))
	}
	pub(crate) fn span(&mut self) -> Result<Option<SourceSpan>> {
		self.optional(|r| {
			let id = SourceId::new(r.word()?);
			SourceSpan::location(id, r.index()?..r.index()?)
				.map_err(|_| Error::invalid("reversed stored span"))
		})
	}
	pub(crate) fn indices(&mut self) -> Result<Vec<usize>> {
		self.list(8, Self::index)
	}
	pub(super) fn ty(&mut self) -> Result<Type> {
		Ok(match self.tag()? {
			0 => Type::Scalar(self.scalar_type()?),
			1 => Type::Array {
				element: self.scalar_type()?,
				dimensions: self.indices()?,
			},
			2 => Type::Qubit(self.index()?),
			3 => Type::Memory,
			4 => Type::Void,
			_ => return Err(Error::invalid("unknown stored type")),
		})
	}
	pub(super) fn id(&mut self, p: &RoutineProgram) -> Result<ValueId> {
		Ok(ValueId::new(p.id, self.index()?))
	}
	pub(super) fn value(&mut self, p: &RoutineProgram) -> Result<Value> {
		Ok(Value {
			id: self.id(p)?,
			ty: self.ty()?,
		})
	}
	pub(super) fn ids(&mut self, p: &RoutineProgram) -> Result<Vec<ValueId>> {
		self.list(8, |r| r.id(p))
	}
	pub(super) fn place(&mut self, p: &RoutineProgram) -> Result<Place> {
		Ok(Place {
			slot: p.slot_id(self.index()?),
			indices: self.ids(p)?,
		})
	}
	pub(super) fn linear_id(&mut self, p: &RoutineProgram) -> Result<LinearId> {
		Ok(LinearId::new(p.id, self.index()?))
	}
	pub(super) fn linear_ids(&mut self, p: &RoutineProgram) -> Result<Vec<LinearId>> {
		self.list(8, |r| r.linear_id(p))
	}
	pub(super) fn linear(&mut self, p: &RoutineProgram) -> Result<Vec<LinearValue>> {
		self.list(9, |r| {
			let id = r.linear_id(p)?;
			let ty = match r.tag()? {
				0 => LinearType::Qubit,
				1 => LinearType::Register {
					width: r.index()?,
					out: r.indices()?,
				},
				2 => LinearType::Held {
					width: r.index()?,
					count: r.index()?,
				},
				3 => LinearType::Order,
				_ => return Err(Error::invalid("unknown stored linear type")),
			};
			Ok(LinearValue { id, ty })
		})
	}
	pub(crate) fn repeat(&mut self) -> Result<RepeatCount> {
		RepeatCount::ONE.checked_mul(self.index()?)
	}
	pub(super) fn modifiers<T>(
		&mut self,
		repeat: impl FnOnce(&mut Self) -> Result<T>,
	) -> Result<CallModifiers<T>> {
		Ok(CallModifiers {
			controls: self.list(1, Self::sign)?,
			adjoint: self.flag()?,
			repeat: repeat(self)?,
		})
	}
	pub(super) fn fixed(&mut self) -> Result<CallModifiers> {
		self.modifiers(Self::repeat)
	}
}
