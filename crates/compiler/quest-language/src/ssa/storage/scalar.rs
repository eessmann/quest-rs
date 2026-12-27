//! Typed classical constants, common to capture banks and CFG instructions.
use super::{Error, Reader, Result, Writer, io::Output};
use crate::classical::{FloatWidth, ScalarType, ScalarValue, ValueError, Width};

fn invalid(_: ValueError) -> Error {
	Error::invalid("invalid stored scalar")
}

impl<W: Output> Writer<'_, W> {
	pub fn scalar_type(&mut self, ty: ScalarType) -> Result<()> {
		self.tag(match ty {
			ScalarType::Bool => 0,
			ScalarType::Bit(_) => 1,
			ScalarType::Int(_) => 2,
			ScalarType::Uint(_) => 3,
			ScalarType::Angle(_) => 4,
			ScalarType::Float(FloatWidth::F32) => 5,
			ScalarType::Float(FloatWidth::F64) => 6,
		})?;
		if let Some(width) = ty.width() {
			self.tag(width.value())?;
		}
		Ok(())
	}

	pub fn scalar(&mut self, value: ScalarValue) -> Result<()> {
		self.scalar_type(value.ty())?;
		self.word(match value.ty() {
			ScalarType::Bool => u64::from(value.to_bool().map_err(invalid)?),
			ScalarType::Float(_) => value.to_f64().map_err(invalid)?.to_bits(),
			_ => value.raw_bits().map_err(invalid)?,
		})
	}
}

impl Reader<'_> {
	pub fn scalar_type(&mut self) -> Result<ScalarType> {
		Ok(match self.tag()? {
			0 => ScalarType::Bool,
			1 => ScalarType::Bit(Width::new(self.tag()?).map_err(invalid)?),
			2 => ScalarType::Int(Width::new(self.tag()?).map_err(invalid)?),
			3 => ScalarType::Uint(Width::new(self.tag()?).map_err(invalid)?),
			4 => ScalarType::Angle(Width::new(self.tag()?).map_err(invalid)?),
			5 => ScalarType::Float(FloatWidth::F32),
			6 => ScalarType::Float(FloatWidth::F64),
			_ => return Err(Error::invalid("unknown scalar type")),
		})
	}

	pub fn scalar(&mut self) -> Result<ScalarValue> {
		let ty = self.scalar_type()?;
		let bits = self.word()?;
		match ty {
			ScalarType::Bool if bits <= 1 => Ok(ScalarValue::boolean(bits == 1)),
			ScalarType::Bool => return Err(Error::invalid("invalid stored boolean")),
			ScalarType::Float(width) => {
				let value = ScalarValue::floating(width, f64::from_bits(bits)).map_err(invalid)?;
				// F32 scalars have already been narrowed. Never round altered bits on load.
				if value.to_f64().map_err(invalid)?.to_bits() != bits {
					return Err(Error::invalid("noncanonical floating scalar"));
				}
				Ok(value)
			}
			ScalarType::Angle(width) => ScalarValue::angle_bits(width, bits),
			ScalarType::Bit(width) | ScalarType::Int(width) | ScalarType::Uint(width) => {
				ScalarValue::unsigned(width, bits).and_then(|value| value.cast(ty))
			}
		}
		.map_err(invalid)
	}
}
