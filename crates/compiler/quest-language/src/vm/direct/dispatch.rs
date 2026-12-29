//! Resolve the ordered physical wires at this visit. Only the coherent
//! walker expands a call, one backend request at a time.
use super::{
	Engine, Frame, Instruction, K, QuantumBackend, Registers, RuntimeCause, RuntimeError,
	scalar_value, selection::width,
};
use crate::{
	GateKind,
	quantum::ControlState,
	ssa::{self, CallArgument},
	vm::{
		GateRequest, QuantumControl,
		caller::{Invocation, Progress},
		direct::prepared::AdmissionEvent,
		prepared::Position,
		repetition::{BoundPower, LaneOrder},
	},
};

// The same resolver produces a scratch request for direct dispatch and
// the retained requests of a fixed broadcast.
const PARAMETERS: usize = {
	let mut max = 0;
	let mut registry = GateKind::ALL;
	while let [kind, rest @ ..] = registry {
		let count = kind.definition().parameter_count;
		if count > max {
			max = count;
		}
		registry = rest;
	}
	max
};

pub(super) struct Builtin<'a> {
	gate: GateKind,
	parameters: [f64; PARAMETERS],
	signs: &'a [ControlState],
	wires: &'a super::workspace::WireBuffer,
	controls: usize,
	pub power: BoundPower,
}

#[derive(Debug)]
pub(super) struct Lane {
	gate: GateKind,
	parameters: [f64; PARAMETERS],
	targets: Vec<usize>,
	controls: Vec<QuantumControl>,
	inverse: bool,
}

impl<'a> Builtin<'a> {
	pub fn resolve<E>(
		frame: &Frame,
		registers: &Registers,
		wires: &'a mut super::workspace::WireBuffer,
		item: &'a Instruction,
		checked: Option<BoundPower>,
	) -> Result<Self, RuntimeCause<E>> {
		let K::Gate {
			gate,
			arguments,
			modifiers,
		} = &item.kind
		else {
			return Err(RuntimeCause::InvalidVerifiedProgram("gate"));
		};
		let mut parameters = [0.0; PARAMETERS];
		for (param, &id) in parameters.iter_mut().zip(arguments) {
			*param = scalar_value(frame, id)?
				.to_f64()
				.map_err(RuntimeCause::Value)?;
		}
		let power = match checked {
			Some(power) => power,
			None => BoundPower::bind(modifiers, |id| scalar_value(frame, id))?,
		};
		wires.0.clear();
		for &id in &item.linear_operands {
			wires.push(registers.get(id)?);
		}
		Ok(Self {
			gate: *gate,
			parameters,
			signs: &modifiers.controls,
			controls: modifiers
				.controls
				.len()
				.saturating_add(gate.definition().intrinsic_controls),
			wires,
			power,
		})
	}

	// The fixed case borrows requests from the publication. Mirror that
	// first lane group with the ordinary scratch request for this visit.
	fn observe(
		&self,
		order: LaneOrder,
		lane: &mut Lane,
		mut observe: impl FnMut(AdmissionEvent<'_>) -> bool,
	) {
		let count = self.power.count();
		if count == 0 {
			if !observe(AdmissionEvent::ZeroBuiltin) {
				return;
			}
			for &value in self
				.parameters
				.iter()
				.take(self.gate.definition().parameter_count)
			{
				if !observe(AdmissionEvent::GateAngle(value)) {
					return;
				}
			}
			for wire in self.wires.intervals() {
				if !observe(AdmissionEvent::Operand {
					base: wire.base,
					width: wire.width,
				}) {
					return;
				}
			}
			return;
		}
		for (index, inverse) in order.lanes().take(self.width().get()) {
			lane.bind(self, index, inverse);
			if !observe(AdmissionEvent::Builtin {
				count,
				request: &lane.request(),
			}) {
				break;
			}
		}
	}

	pub fn width(&self) -> std::num::NonZeroUsize {
		width(self.wires.intervals())
	}

	pub fn lane_bytes(&self) -> Option<usize> {
		let targets = self.wires.intervals().len().checked_sub(self.controls)?;
		size_of::<Lane>()
			.checked_add(size_of::<QuantumControl>().checked_mul(self.controls)?)?
			.checked_add(size_of::<usize>().checked_mul(targets)?)
	}

	pub fn lane(&self) -> Result<Lane, std::collections::TryReserveError> {
		Lane::reserve(
			self.controls,
			self.wires.intervals().len().saturating_sub(self.controls),
		)
	}
}
impl super::Scratch {
	// An assertion ends this run. Give back all request buffers before
	// allocating its owned message out of the same scratch allowance.
	pub fn release(&mut self) {
		self.lane.targets = Vec::new();
		self.lane.controls = Vec::new();
		self.operands.0 = Vec::new();
		self.wires.0 = Vec::new();
		self.references = Vec::new();
		self.angles = Vec::new();
	}
}

impl Lane {
	pub fn reserve(
		control_count: usize,
		target_count: usize,
	) -> Result<Self, std::collections::TryReserveError> {
		let mut targets = Vec::new();
		let mut controls = Vec::new();
		targets.try_reserve_exact(target_count)?;
		controls.try_reserve_exact(control_count)?;
		Ok(Self {
			gate: GateKind::X,
			parameters: [0.0; PARAMETERS],
			targets,
			controls,
			inverse: false,
		})
	}

	pub fn bind(&mut self, builtin: &Builtin<'_>, lane: usize, inverse: bool) {
		self.gate = builtin.gate;
		self.parameters = builtin.parameters;
		self.inverse = inverse;
		self.controls.clear();
		self.targets.clear();
		for (i, wire) in builtin.wires.intervals().enumerate() {
			let qubit = wire.lane(lane).base;
			if i < builtin.controls {
				self.controls.push(QuantumControl {
					qubit,
					positive: builtin.signs.get(i) != Some(&ControlState::Zero),
				});
			} else {
				self.targets.push(qubit);
			}
		}
	}

	pub fn request(&self) -> GateRequest<'_> {
		GateRequest {
			gate: self.gate,
			// PARAMETERS is the maximum over this same registry.
			parameters: self
				.parameters
				.split_at(self.gate.definition().parameter_count)
				.0,
			controls: &self.controls,
			targets: &self.targets,
			inverse: self.inverse,
		}
	}
}

impl<'a, B: super::Mode<'a>> Engine<'a, '_, B> {
	fn radians(&self, id: ssa::ValueId) -> Result<f64, RuntimeError<B::Error>> {
		scalar_value(self.frame, id)
			.and_then(|value| value.to_f64().map_err(RuntimeCause::Value))
			.map_err(|cause| self.state.error(cause))
	}

	pub(super) fn gate(
		&mut self,
		position: Position,
		item: &Instruction,
		registers: &Registers,
		power: Option<BoundPower>,
	) -> Result<(), RuntimeError<B::Error>> {
		// A fixed zero has no retained request. During observed admission
		// read its already evaluated arguments and intervals from the frame
		// using the same resolver as a late-bound zero. Never make a lane.
		if let Some((entry, requests)) = self.prepared.and_then(|dispatch| dispatch.fixed(position))
			&& (!B::OBSERVE || entry.steps != 0 || !self.mode.observing())
		{
			self.state.charge::<B>(entry.steps)?;
			let Some(effects) = self.mode.effects() else {
				if B::OBSERVE && self.mode.observing() {
					entry.observe(|event| self.mode.observe(event));
				}
				if entry.steps != 0 {
					self.mode.activate(position)?;
				}
				return Ok(());
			};
			for (id, request) in requests {
				effects
					.backend
					.apply_prepared_gate(id, request)
					.map_err(|e| self.state.error(RuntimeCause::Backend(e)))?;
			}
			return Ok(());
		}
		let builtin = Builtin::resolve(self.frame, registers, &mut self.scratch.wires, item, power)
			.map_err(|c| self.state.error(c))?;
		let order = if B::REPLAY {
			builtin.power.order(builtin.width(), true, false)
		} else {
			let broadcast = builtin
				.power
				.builtin(builtin.width(), self.state.remaining())
				.map_err(|c| self.state.error(c))?;
			self.state.charge::<B>(broadcast.steps())?;
			broadcast.order
		};
		let Some(effects) = self.mode.effects() else {
			if B::OBSERVE && self.mode.observing() {
				builtin.observe(order, &mut self.scratch.lane, |event| {
					self.mode.observe(event)
				});
			}
			if builtin.power.count() != 0 {
				self.mode.activate(position)?;
			}
			return Ok(());
		};
		let request = &mut self.scratch.lane;
		let prepared = self.prepared.and_then(|d| d.builtin(position));
		for (lane, inverse) in order.lanes() {
			request.bind(&builtin, lane, inverse);
			// A displaced gate never has a fixed or late lane. Keep
			// resolution, validation and source debits above this call.
			if prepared.is_none()
				&& let Some(visit) = &mut effects.visit
			{
				visit(effects.backend, position.0, position.1, request.request())
					.map_err(|cause| self.state.error(cause))?;
				continue;
			}
			match &prepared {
				Some(id) => effects
					.backend
					.apply_prepared_gate(id(lane), request.request()),
				None => effects.backend.apply_gate(request.request()),
			}
			.map_err(|e| self.state.error(RuntimeCause::Backend(e)))?;
		}
		Ok(())
	}

	pub(super) fn call(
		&mut self,
		item: &Instruction,
		registers: &Registers,
		power: Option<BoundPower>,
		position: Position,
	) -> Result<(), RuntimeError<B::Error>> {
		let K::Call {
			region,
			arguments,
			modifiers,
			..
		} = &item.kind
		else {
			return Err(self.invalid("call"));
		};
		self.scratch.angles.clear();
		for argument in arguments {
			if let CallArgument::Value(id) = argument {
				let angle = self.radians(*id)?;
				self.scratch.angles.push(angle);
			}
		}
		let power = power
			.map_or_else(|| self.bind(modifiers), Ok)
			.map_err(|c| self.state.error(c))?;
		let operands = self
			.scratch
			.operands
			.resolve(registers, &item.linear_operands)
			.map_err(|c| self.state.error(c))?;
		let invocation = Invocation {
			routine: *region,
			width: width(operands.iter().copied()),
			power,
			angles: &self.scratch.angles,
		};
		let progress = Progress {
			context: &self.state.context,
			steps: self.state.steps,
			instruction: position.1,
			span: item.span,
			completed_measurements: self.state.completed_measurements,
			completed_resets: self.state.completed_resets,
		};
		let Some(effects) = self.mode.effects() else {
			self.state.steps = if B::OBSERVE && self.mode.observing() {
				self.mode.observe(AdmissionEvent::Call {
					count: power.count(),
					adjoint: power.adjoint(),
					controls: &modifiers.controls,
				});
				for wire in operands {
					if !self.mode.observe(AdmissionEvent::Operand {
						base: wire.base,
						width: wire.width,
					}) {
						break;
					}
				}
				for &angle in invocation.angles {
					if !self.mode.observe(AdmissionEvent::Actual(angle)) {
						break;
					}
				}
				self.coherent.check(invocation, progress, |event| {
					self.mode.observe(event);
				})?
			} else {
				self.coherent.check(invocation, progress, |_| {})?
			};
			if power.count() != 0 {
				self.mode.activate(position)?;
			}
			return Ok(());
		};
		let prepared = self.prepared.and_then(|d| d.call(position));
		if B::REPLAY {
			return self
				.coherent
				.replay(
					invocation,
					operands,
					&modifiers.controls,
					prepared,
					effects.backend,
					effects.handlers.matrix,
				)
				.map_err(|cause| self.state.error(cause));
		}
		self.state.steps = self.coherent.execute(
			invocation,
			progress,
			operands,
			&modifiers.controls,
			prepared,
			effects.backend,
		)?;
		Ok(())
	}

	pub(super) fn sample(
		&mut self,
		item: &Instruction,
		registers: &Registers,
	) -> Result<(), RuntimeError<B::Error>> {
		use crate::{
			classical::ScalarType,
			ssa::Type,
			vm::{RuntimeValue, execution::classical, storage::bits},
		};
		let operand = item
			.linear_operands
			.first()
			.ok_or_else(|| self.invalid("missing operand"))?;
		let range = registers.get(*operand).map_err(|c| self.state.error(c))?;
		let Some(effects) = self.mode.effects() else {
			return Err(self.invalid("closed sampling"));
		};
		if matches!(item.kind, K::Measure) {
			let mut raw = 0u64;
			for (i, wire) in range.range().enumerate() {
				self.state.charge::<B>(1)?;
				if effects
					.backend
					.measure(wire)
					.map_err(|e| self.state.error(RuntimeCause::Backend(e)))?
				{
					// Verification bounds the register and result width to 64.
					raw |= 1u64
						.checked_shl(u32::try_from(i).unwrap_or(u32::MAX))
						.unwrap_or_default();
				}
				self.state.completed_measurements =
					self.state.completed_measurements.saturating_add(1);
			}
			let Some(Type::Scalar(ScalarType::Bit(width))) = item.results.first().map(|v| &v.ty)
			else {
				return Err(self.invalid("measurement width"));
			};
			let value = bits(*width, raw).map_err(|c| self.state.error(c))?;
			classical::bind_results(self.frame, item, [RuntimeValue::Scalar(value)])
				.map_err(|c| self.state.error(c))
		} else {
			for wire in range.range() {
				self.state.charge::<B>(1)?;
				effects
					.backend
					.reset(wire)
					.map_err(|e| self.state.error(RuntimeCause::Backend(e)))?;
				self.state.completed_resets = self.state.completed_resets.saturating_add(1);
			}
			Ok(())
		}
	}

	pub(super) fn effect(
		&mut self,
		position: Position,
		item: &Instruction,
		registers: &Registers,
	) -> Result<(), RuntimeError<B::Error>> {
		use crate::{
			QuantumPayload,
			vm::{ChannelRequest, MatrixRequest},
		};
		let targets = &mut self.scratch.wires.0;
		targets.clear();
		if !matches!(item.kind, K::Barrier { all: true }) {
			for &id in &item.linear_operands {
				let wires = registers.get(id).map_err(|c| self.state.error(c))?;
				targets.extend(wires.range());
			}
		}
		self.state.charge::<B>(1)?;
		let Some(effects) = self.mode.effects() else {
			if matches!(item.kind, K::Payload { .. }) {
				if B::OBSERVE && self.mode.observing() {
					self.mode.observe(AdmissionEvent::Payload(targets));
				}
				self.mode.activate(position)?;
			} else if B::OBSERVE && self.mode.observing() {
				self.mode.observe(AdmissionEvent::Barrier(targets));
			}
			return Ok(());
		};
		let result = if let K::Payload { capture } = item.kind {
			let payload = effects
				.handlers
				.program
				.captures()
				.quantum
				.get(&capture)
				.ok_or_else(|| {
					self.state
						.error(RuntimeCause::InvalidVerifiedProgram("payload"))
				})?;
			match payload {
				QuantumPayload::Matrix {
					matrix,
					control_states,
				} => {
					let apply = effects.handlers.matrix.ok_or_else(|| {
						self.state
							.error(RuntimeCause::InvalidVerifiedProgram("matrix handler"))
					})?;
					// Raw payloads carry controls in a prefix. Coherent
					// instructions instead have a separate control suffix.
					let (prefix, targets) = targets
						.split_at_checked(control_states.len())
						.ok_or_else(|| {
							self.state
								.error(RuntimeCause::InvalidVerifiedProgram("matrix prefix"))
						})?;
					let controls = &mut self.scratch.lane.controls;
					controls.clear();
					controls.extend(
						prefix
							.iter()
							.zip(control_states.iter())
							.map(|(&qubit, &positive)| QuantumControl { qubit, positive }),
					);
					apply(
						effects.backend,
						MatrixRequest {
							capture,
							matrix,
							targets,
							controls,
							adjoint: false,
						},
					)
				}
				QuantumPayload::Channel(channel) => {
					let apply = effects.handlers.channel.ok_or_else(|| {
						self.state
							.error(RuntimeCause::InvalidVerifiedProgram("channel handler"))
					})?;
					apply(
						effects.backend,
						ChannelRequest {
							capture,
							channel,
							targets,
						},
					)
				}
			}
		} else {
			effects.backend.barrier(targets)
		};
		result.map_err(|e| self.state.error(RuntimeCause::Backend(e)))
	}
}
