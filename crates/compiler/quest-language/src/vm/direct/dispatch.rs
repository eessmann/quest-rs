//! Resolve the ordered physical wires at this visit. Only the coherent
//! walker expands a call, one backend request at a time.
use super::{
	Engine, Frame, Instruction, K, QuantumBackend, Registers, RuntimeCause, RuntimeError, Wires,
	scalar_value, selection::width,
};
use crate::{
	GateKind,
	quantum::ControlState,
	ssa::{self, CallArgument},
	vm::{
		GateRequest, QuantumControl,
		caller::{Invocation, Progress},
		prepared::Position,
		repetition::BoundPower,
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
	wires: Vec<Wires>,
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
		let wires = registers.resolve(&item.linear_operands)?;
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

	pub fn width(&self) -> std::num::NonZeroUsize {
		width(&self.wires)
	}

	pub fn lane_bytes(&self) -> Option<usize> {
		let targets = self.wires.len().checked_sub(self.controls)?;
		size_of::<Lane>()
			.checked_add(size_of::<QuantumControl>().checked_mul(self.controls)?)?
			.checked_add(size_of::<usize>().checked_mul(targets)?)
	}

	pub fn lane(&self) -> Result<Lane, std::collections::TryReserveError> {
		let mut targets = Vec::new();
		let mut controls = Vec::new();
		targets.try_reserve_exact(self.wires.len().saturating_sub(self.controls))?;
		controls.try_reserve_exact(self.controls)?;
		Ok(Lane {
			gate: self.gate,
			parameters: self.parameters,
			targets,
			controls,
			inverse: false,
		})
	}
}

impl Lane {
	pub fn bind(&mut self, builtin: &Builtin<'_>, lane: usize, inverse: bool) {
		self.inverse = inverse;
		self.controls.clear();
		self.targets.clear();
		self.controls
			.extend(
				builtin
					.wires
					.iter()
					.take(builtin.controls)
					.enumerate()
					.map(|(i, w)| QuantumControl {
						qubit: w.lane(lane).base,
						positive: builtin.signs.get(i) != Some(&ControlState::Zero),
					}),
			);
		self.targets.extend(
			builtin
				.wires
				.iter()
				.skip(builtin.controls)
				.map(|w| w.lane(lane).base),
		);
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

impl<B: QuantumBackend> Engine<'_, B> {
	fn radians(&self, id: ssa::ValueId) -> Result<f64, RuntimeError<B::Error>> {
		scalar_value(&self.frame, id)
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
		if let Some((steps, requests)) = self.prepared.and_then(|dispatch| dispatch.fixed(position))
		{
			self.state.charge(steps)?;
			for (id, request) in requests {
				self.backend
					.apply_prepared_gate(id, request)
					.map_err(|e| self.state.error(RuntimeCause::Backend(e)))?;
			}
			return Ok(());
		}
		let builtin = Builtin::resolve(&self.frame, registers, item, power)
			.map_err(|c| self.state.error(c))?;
		let broadcast = builtin
			.power
			.builtin(builtin.width(), self.state.remaining())
			.map_err(|c| self.state.error(c))?;
		self.state.charge(broadcast.steps())?;
		let mut request = builtin
			.lane()
			.map_err(|_| self.state.error(RuntimeCause::Allocation))?;
		let prepared = self.prepared.and_then(|d| d.builtin(position));
		for (lane, inverse) in broadcast.lanes() {
			request.bind(&builtin, lane, inverse);
			// A displaced gate never has a fixed or late lane. Keep
			// resolution, validation and source debits above this call.
			if prepared.is_none()
				&& let Some(visit) = &mut self.visit
			{
				visit(self.backend, position.0, position.1, request.request())
					.map_err(|cause| self.state.error(cause))?;
				continue;
			}
			match &prepared {
				Some(id) => self
					.backend
					.apply_prepared_gate(id(lane), request.request()),
				None => self.backend.apply_gate(request.request()),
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
		let mut angles = Vec::with_capacity(arguments.len());
		for argument in arguments {
			if let CallArgument::Value(id) = argument {
				angles.push(self.radians(*id)?);
			}
		}
		let power = power
			.map_or_else(|| self.bind(modifiers), Ok)
			.map_err(|c| self.state.error(c))?;
		let operands = registers
			.resolve(&item.linear_operands)
			.map_err(|c| self.state.error(c))?;
		let invocation = Invocation {
			routine: *region,
			width: width(&operands),
			power,
			angles: &angles,
		};
		let progress = Progress {
			context: &self.state.context,
			steps: self.state.steps,
			instruction: position.1,
			span: item.span,
			completed_measurements: self.state.completed_measurements,
			completed_resets: self.state.completed_resets,
		};
		self.state.steps = self.coherent.execute(
			invocation,
			progress,
			&operands,
			&modifiers.controls,
			self.prepared.and_then(|d| d.call(position)),
			self.backend,
		)?;
		Ok(())
	}

	pub(super) fn sample(
		&mut self,
		item: &Instruction,
		registers: &Registers,
	) -> Result<(), RuntimeError<B::Error>> {
		use crate::vm::{ClassicalValue, RuntimeValue, bit_value, execution::classical};
		let operand = item
			.linear_operands
			.first()
			.ok_or_else(|| self.invalid("missing operand"))?;
		let range = registers.get(*operand).map_err(|c| self.state.error(c))?;
		if matches!(item.kind, K::Measure) {
			let mut bits = Vec::with_capacity(range.width);
			for wire in range.range() {
				self.state.charge(1)?;
				bits.push(
					self.backend
						.measure(wire)
						.map_err(|e| self.state.error(RuntimeCause::Backend(e)))?,
				);
				self.state.completed_measurements =
					self.state.completed_measurements.saturating_add(1);
			}
			let value = bit_value(&bits).map_err(|c| self.state.error(c))?;
			classical::bind_results(
				&mut self.frame,
				item,
				vec![RuntimeValue::Classical(ClassicalValue::Scalar(value))],
			)
			.map_err(|c| self.state.error(c))
		} else {
			for wire in range.range() {
				self.state.charge(1)?;
				self.backend
					.reset(wire)
					.map_err(|e| self.state.error(RuntimeCause::Backend(e)))?;
				self.state.completed_resets = self.state.completed_resets.saturating_add(1);
			}
			Ok(())
		}
	}

	pub(super) fn effect(
		&mut self,
		item: &Instruction,
		registers: &Registers,
	) -> Result<(), RuntimeError<B::Error>> {
		use crate::{
			QuantumPayload,
			vm::{ChannelRequest, MatrixRequest},
		};
		let mut targets = Vec::new();
		if !matches!(item.kind, K::Barrier { all: true }) {
			let operands = registers
				.resolve(&item.linear_operands)
				.map_err(|c| self.state.error(c))?;
			targets.reserve_exact(operands.iter().map(|wire| wire.width).sum());
			for wires in operands {
				targets.extend(wires.range());
			}
		}
		self.state.charge(1)?;
		let result = if let K::Payload { capture } = item.kind {
			let payload = self
				.handlers
				.program
				.captures()
				.quantum
				.get(&capture)
				.ok_or_else(|| self.invalid("payload"))?;
			match payload {
				QuantumPayload::Matrix {
					matrix,
					control_states,
				} => {
					let apply = self
						.handlers
						.matrix
						.ok_or_else(|| self.invalid("matrix handler"))?;
					// Raw payloads carry controls in a prefix. Coherent
					// instructions instead have a separate control suffix.
					let (prefix, targets) = targets
						.split_at_checked(control_states.len())
						.ok_or_else(|| self.invalid("matrix prefix"))?;
					let controls = prefix
						.iter()
						.zip(control_states.iter())
						.map(|(&qubit, &positive)| QuantumControl { qubit, positive })
						.collect::<Vec<_>>();
					apply(
						self.backend,
						MatrixRequest {
							capture,
							matrix,
							targets,
							controls: &controls,
							adjoint: false,
						},
					)
				}
				QuantumPayload::Channel(channel) => {
					let apply = self
						.handlers
						.channel
						.ok_or_else(|| self.invalid("channel handler"))?;
					apply(
						self.backend,
						ChannelRequest {
							capture,
							channel,
							targets: &targets,
						},
					)
				}
			}
		} else {
			self.backend.barrier(&targets)
		};
		result.map_err(|e| self.state.error(RuntimeCause::Backend(e)))
	}
}
