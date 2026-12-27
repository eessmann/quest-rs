//! Resolve the ordered physical wires at this visit. Only the coherent
//! walker expands a call, one backend request at a time.
use super::{
	Engine, Instruction, K, QuantumBackend, Registers, RuntimeCause, RuntimeError, scalar_value,
	selection::width,
};
use crate::{
	GateKind,
	quantum::ControlState,
	ssa::{self, CallArgument},
	vm::{
		GateRequest, QuantumControl,
		caller::{Invocation, Progress},
		repetition::BoundPower,
	},
};

impl<B: QuantumBackend> Engine<'_, B> {
	fn radians(&self, id: ssa::ValueId) -> Result<f64, RuntimeError<B::Error>> {
		scalar_value(&self.frame, id)
			.and_then(|value| value.to_f64().map_err(RuntimeCause::Value))
			.map_err(|cause| self.state.error(cause))
	}

	pub(super) fn gate(
		&mut self,
		item: &Instruction,
		registers: &Registers,
		power: Option<BoundPower>,
	) -> Result<(), RuntimeError<B::Error>> {
		let K::Gate {
			gate,
			arguments,
			modifiers,
		} = &item.kind
		else {
			return Err(self.invalid("gate"));
		};
		let mut params = [0.0; GateKind::U.definition().parameter_count];
		let parameters = params
			.get_mut(..arguments.len())
			.ok_or_else(|| self.invalid("gate arguments"))?;
		for (param, &value) in parameters.iter_mut().zip(arguments) {
			*param = self.radians(value)?;
		}
		let power = power
			.map_or_else(|| self.bind(modifiers), Ok)
			.map_err(|c| self.state.error(c))?;
		let operands = registers
			.resolve(&item.linear_operands)
			.map_err(|c| self.state.error(c))?;
		let broadcast = power
			.builtin(width(&operands), self.state.remaining())
			.map_err(|c| self.state.error(c))?;
		self.state.charge(broadcast.steps())?;
		let n = modifiers
			.controls
			.len()
			.saturating_add(gate.definition().intrinsic_controls);
		let (control_wires, target_wires) = operands
			.split_at_checked(n)
			.ok_or_else(|| self.invalid("gate controls"))?;
		let mut controls = Vec::with_capacity(n);
		let mut targets = Vec::with_capacity(target_wires.len());
		for (lane, inverse) in broadcast.lanes() {
			controls.clear();
			targets.clear();
			controls.extend(
				control_wires
					.iter()
					.enumerate()
					.map(|(i, w)| QuantumControl {
						qubit: w.lane(lane).base,
						positive: modifiers.controls.get(i) != Some(&ControlState::Zero),
					}),
			);
			targets.extend(target_wires.iter().map(|w| w.lane(lane).base));
			self.backend
				.apply_gate(GateRequest {
					gate: *gate,
					parameters,
					targets: &targets,
					controls: &controls,
					inverse,
				})
				.map_err(|e| self.state.error(RuntimeCause::Backend(e)))?;
		}
		Ok(())
	}

	pub(super) fn call(
		&mut self,
		item: &Instruction,
		registers: &Registers,
		power: Option<BoundPower>,
		instruction: usize,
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
			instruction,
			span: item.span,
			completed_measurements: self.state.completed_measurements,
			completed_resets: self.state.completed_resets,
		};
		self.state.steps = self.coherent.execute(
			invocation,
			progress,
			&operands,
			&modifiers.controls,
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
