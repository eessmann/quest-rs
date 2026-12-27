//! Operand constraints imposed by physical operations.
use super::{Error, Instruction, K, Origin, Owner, Ownership, Result, SlotId, Type};
use crate::classical::{ScalarType, Width};

impl<R: Owner> Ownership<'_, R> {
	fn width(&self, origin: Origin<'_, R>) -> Result<usize> {
		match origin {
			Origin::Whole(id) => self.slot_width(id),
			Origin::Element(..) => Ok(1),
			Origin::Selected { width, .. } => Ok(width),
			_ => Err(Error::invalid("operation needs qubits or a whole register")),
		}
	}

	fn broadcast(&self, inputs: &[Origin<'_, R>]) -> Result<()> {
		let mut lanes = 1;
		for input in inputs {
			let width = self.width(*input)?;
			if width > 1 {
				if lanes != 1 && lanes != width {
					return Err(Error::invalid("broadcast widths differ"));
				}
				lanes = width;
			}
		}
		Ok(())
	}

	pub(super) fn operation(
		&self,
		item: &Instruction<R>,
		inputs: &[Origin<'_, R>],
		positions: &[SlotId],
	) -> Result<()> {
		match &item.kind {
			K::Gate { .. } => self.broadcast(inputs)?,
			K::Call { region, .. } => {
				let callee = self
					.program
					.get(*region)
					.ok_or_else(|| Error::invalid("missing callee"))?;
				let selected = usize::from(matches!(inputs.first(), Some(Origin::Selected { .. })));
				if self.groups != selected
					|| self.taken
						!= inputs
							.iter()
							.filter(|input| matches!(input, Origin::Element(..)))
							.count()
				{
					return Err(Error::invalid(
						"a register unrelated to the call is not whole",
					));
				}
				if callee.body.allows_controls() {
					self.broadcast(inputs)?;
				} else {
					let formal = callee.parameters.iter().filter_map(|id| {
						match self.program.slots.get(id.index())?.ty {
							Type::Qubit(width) => Some(width),
							_ => None,
						}
					});
					for (input, width) in inputs.iter().zip(formal) {
						if self.width(*input)? != width {
							return Err(Error::invalid("wrong quantum parameter width"));
						}
					}
				}
			}
			K::Payload { .. } => {
				for input in inputs {
					if self.width(*input)? != 1 {
						return Err(Error::invalid("payload operands must be individual qubits"));
					}
				}
			}
			K::Measure | K::Reset => {
				let [input] = inputs else {
					return Err(Error::invalid("measurement or reset requires one input"));
				};
				if matches!(item.kind, K::Measure) {
					let bits = u8::try_from(self.width(*input)?)
						.ok()
						.and_then(|n| Width::new(n).ok())
						.ok_or_else(|| Error::invalid("measurement width exceeds 64 bits"))?;
					if !matches!(item.results.as_slice(), [result] if result.ty == Type::Scalar(ScalarType::Bit(bits)))
					{
						return Err(Error::invalid(
							"measurement bit result does not match input width",
						));
					}
				}
			}
			K::Barrier { all: true } => {
				if inputs.len() != positions.len()
					|| inputs
						.iter()
						.zip(positions)
						.any(|(input, id)| !matches!(input, Origin::Whole(slot) if slot == id))
				{
					return Err(Error::invalid(
						"bare barrier must cover every whole slot in order",
					));
				}
			}
			K::Barrier { all: false } if inputs.is_empty() => {
				return Err(Error::invalid("explicit barrier has no operands"));
			}
			_ => {}
		}
		Ok(())
	}
}
