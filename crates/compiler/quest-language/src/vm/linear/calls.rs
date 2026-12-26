//! Classical bindings are local to their region. The quantum signature
//! passes only whole physical intervals, leaving any remainders in the caller.
use super::super::{
	Binding, Frame, GateBuffer, OwnedGate, QuantumBackend, QuantumControl, QuantumKind,
	RuntimeCause, RuntimeValue, Sink, VmResult, get_value, storage::addresses_overlap,
};
use super::{Engine, K, registers::Registers};
use crate::ssa::{
	Region,
	linear::{CallArgument, Instruction},
};
use std::{borrow::Cow, cell::RefCell, rc::Rc};

impl<B: QuantumBackend> Engine<'_, B> {
	fn bind_parameters(
		&self,
		frame: &mut Frame,
		callee: &Region,
		arguments: &[CallArgument],
	) -> VmResult<(), B::Error> {
		for (arg, slot) in arguments.iter().zip(&callee.parameters) {
			let binding = match arg {
				CallArgument::Quantum => continue,
				CallArgument::Reference { place, .. } => {
					Binding::Reference(self.resolve_place(frame, place)?)
				}
				CallArgument::Value(id) => Binding::Owned(Rc::new(RefCell::new(Some(
					get_value(frame, *id).map_err(|c| self.fault(c))?,
				)))),
			};
			let target = frame
				.slots
				.get_mut(slot.index())
				.ok_or_else(|| self.invalid("parameter"))?;
			*target = Some(binding);
		}
		let references = arguments
			.iter()
			.zip(&callee.parameters)
			.filter_map(|(arg, slot)| {
				let CallArgument::Reference { mutable, .. } = arg else {
					return None;
				};
				let Binding::Reference(address) = frame.slots.get(slot.index())?.as_ref()? else {
					return None;
				};
				Some((address, *mutable))
			});
		for (i, (left, mutable)) in references.clone().enumerate() {
			for (right, other) in references.clone().skip(i.saturating_add(1)) {
				if (mutable || other) && addresses_overlap(left, right) {
					return Err(self.fault(RuntimeCause::Alias));
				}
			}
		}
		Ok(())
	}

	pub(super) fn call(
		&mut self,
		frame: &mut Frame,
		registers: &Registers,
		item: &Instruction,
		sink: &mut Sink<'_>,
	) -> VmResult<Option<RuntimeValue>, B::Error> {
		let K::Call {
			region,
			arguments,
			modifiers,
			..
		} = &item.kind
		else {
			return Err(self.invalid("call"));
		};
		let callee = self
			.program
			.regions
			.get(region.index())
			.ok_or_else(|| self.invalid("callee"))?;
		self.bind_parameters(frame, callee, arguments)?;
		let (operands, controls) = item
			.call_operands()
			.ok_or_else(|| self.invalid("call operands"))?;
		let wires = registers.resolve(operands).map_err(|c| self.fault(c))?;
		if !callee.gate {
			let result = self.region(frame, *region, wires, sink)?;
			// Retaining references beyond the call could keep a caller's
			// previous array alive when that caller is entered again.
			for slot in &callee.parameters {
				let cell = frame
					.slots
					.get_mut(slot.index())
					.ok_or_else(|| self.invalid("parameter"))?;
				*cell = None;
			}
			return Ok(result);
		}
		let modifier = self.modifier_values(frame, modifiers)?;
		let external = registers.resolve(controls).map_err(|c| self.fault(c))?;
		let width = wires
			.iter()
			.chain(&external)
			.map(|w| w.width)
			.max()
			.unwrap_or(1);
		let mut buffer = GateBuffer::default();
		for lane in 0..width {
			let first = buffer.requests.len();
			let selected = wires.iter().map(|w| w.lane(lane));
			if let Some(oracle) = &callee.oracle {
				self.dispatch(
					Cow::Owned(OwnedGate {
						kind: QuantumKind::Oracle(oracle.index()),
						parameters: Vec::new(),
						targets: selected.map(|w| w.base).collect(),
						controls: Vec::new(),
						inverse: false,
					}),
					&mut Sink::Buffer(&mut buffer),
					None,
				)?;
			} else {
				self.region(
					frame,
					*region,
					selected.collect(),
					&mut Sink::Buffer(&mut buffer),
				)?;
			}
			let controls = external
				.iter()
				.zip(&modifier.controls)
				.map(|(w, &positive)| QuantumControl {
					qubit: w.lane(lane).base,
					positive,
				})
				.collect::<Vec<_>>();
			self.add_external_controls(&mut buffer, first, &controls)?;
		}
		if modifier.exact_inverse
			&& buffer
				.requests
				.iter()
				.any(|r| matches!(r.kind, QuantumKind::Oracle(_)))
		{
			return Err(self.fault(RuntimeCause::Unsupported(
				"exact inverse or negative power of a numerical oracle",
			)));
		}
		if modifier.inverse {
			buffer.requests.reverse();
			for gate in &mut buffer.requests {
				gate.inverse = !gate.inverse;
			}
		}
		self.replay(&buffer.requests, modifier.repetitions, sink)?;
		self.storage_used = self.storage_used.saturating_sub(buffer.bytes);
		Ok(None)
	}
}
