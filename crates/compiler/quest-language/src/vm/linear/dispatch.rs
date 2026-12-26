//! Resolve and dispatch requests in repetition and then broadcast lane order.
use super::super::{
	DispatchId, Frame, GateBuffer, GateRequest, ModifierValues, OracleRequest, OwnedGate,
	QuantumBackend, QuantumControl, QuantumKind, RuntimeCause, Sink, VmResult, gate_storage,
	scalar_value,
};
use super::{Engine, K, registers::Registers};
use crate::{
	classical::ValueError,
	ssa::{GateModifier, linear::Instruction},
};
use std::borrow::Cow;

impl<B: QuantumBackend> Engine<'_, B> {
	pub(super) fn gate(
		&mut self,
		frame: &Frame,
		registers: &Registers,
		item: &Instruction,
		sink: &mut Sink<'_>,
	) -> VmResult<(), B::Error> {
		let K::Gate {
			gate,
			arguments,
			modifiers,
		} = &item.kind
		else {
			return Err(self.invalid("gate"));
		};
		let parameters = arguments
			.iter()
			.map(|&id| {
				let value = scalar_value(frame, id)?
					.to_f64()
					.map_err(RuntimeCause::Value)?;
				if value.is_finite() {
					Ok(value)
				} else {
					Err(RuntimeCause::Value(ValueError::NonFinite))
				}
			})
			.collect::<Result<Vec<_>, _>>()
			.map_err(|c| self.fault(c))?;
		let modifier = self.modifier_values(frame, modifiers)?;
		let resolved = registers
			.resolve(&item.linear_operands)
			.map_err(|c| self.fault(c))?;
		let width = resolved.iter().map(|w| w.width).max().unwrap_or(1);
		let count = modifier
			.controls
			.len()
			.checked_add(gate.definition().intrinsic_controls)
			.ok_or_else(|| self.fault(RuntimeCause::StorageLimit))?;
		let (controls, targets) = resolved
			.split_at_checked(count)
			.ok_or_else(|| self.invalid("controls"))?;
		let dispatches = width
			.checked_mul(modifier.repetitions)
			.ok_or_else(|| self.fault(RuntimeCause::StepLimit))?;
		self.charge(dispatches)?;
		if let Sink::Buffer(buffer) = sink {
			// The complete expansion is known before its first allocation.
			// Dispatch below accounts each lane as it becomes occupied.
			let required = size_of::<OwnedGate>()
				.checked_add(std::mem::size_of_val(parameters.as_slice()))
				.and_then(|n| {
					n.checked_add(controls.len().checked_mul(size_of::<QuantumControl>())?)
				})
				.and_then(|n| n.checked_add(targets.len().checked_mul(size_of::<usize>())?))
				.and_then(|n| n.checked_mul(dispatches));
			if required
				.is_none_or(|n| n > self.limits.storage_bytes.saturating_sub(self.storage_used))
			{
				return Err(self.fault(RuntimeCause::StorageLimit));
			}
			buffer
				.requests
				.try_reserve_exact(dispatches)
				.map_err(|_| self.fault(RuntimeCause::Allocation))?;
		}
		for _ in 0..modifier.repetitions {
			for lane in 0..width {
				let controls = controls
					.iter()
					.enumerate()
					.map(|(i, w)| QuantumControl {
						qubit: w.lane(lane).base,
						positive: modifier.controls.get(i).copied().unwrap_or(true),
					})
					.collect();
				let targets = targets.iter().map(|w| w.lane(lane).base).collect();
				self.dispatch(
					Cow::Owned(OwnedGate {
						kind: QuantumKind::Builtin(*gate),
						parameters: parameters.clone(),
						targets,
						controls,
						inverse: modifier.inverse,
					}),
					sink,
					None,
				)?;
			}
		}
		Ok(())
	}

	pub(super) fn modifier_values(
		&self,
		frame: &Frame,
		modifiers: &[GateModifier],
	) -> VmResult<ModifierValues, B::Error> {
		let mut inverse = false;
		let mut exact_inverse = false;
		let mut repetitions = 1i128;
		let mut controls = Vec::new();
		for modifier in modifiers {
			match modifier {
				GateModifier::Inverse => {
					inverse = !inverse;
					exact_inverse = true;
				}
				GateModifier::Adjoint => inverse = !inverse,
				GateModifier::Control { positive, count } => {
					controls
						.try_reserve_exact(*count)
						.map_err(|_| self.fault(RuntimeCause::Allocation))?;
					controls.extend(std::iter::repeat_n(*positive, *count));
				}
				GateModifier::Power(id) => {
					let power = self.power(frame, *id)?;
					exact_inverse |= power < 0;
					repetitions = repetitions
						.checked_mul(power)
						.ok_or_else(|| self.fault(RuntimeCause::StepLimit))?;
				}
			}
		}
		Ok(ModifierValues {
			exact_inverse,
			inverse: inverse ^ (repetitions < 0),
			repetitions: self.magnitude(repetitions)?,
			controls,
		})
	}

	pub(super) fn add_external_controls(
		&mut self,
		buffer: &mut GateBuffer,
		first: usize,
		external: &[QuantumControl],
	) -> VmResult<(), B::Error> {
		if external.is_empty() {
			return Ok(());
		}
		let requests = buffer
			.requests
			.get_mut(first..)
			.ok_or_else(|| self.invalid("gate buffer index"))?;
		let added = requests
			.len()
			.checked_mul(std::mem::size_of_val(external))
			.ok_or_else(|| self.fault(RuntimeCause::StorageLimit))?;
		self.storage_used = self
			.storage_used
			.checked_add(added)
			.filter(|&n| n <= self.limits.storage_bytes)
			.ok_or_else(|| self.fault(RuntimeCause::StorageLimit))?;
		buffer.bytes = buffer
			.bytes
			.checked_add(added)
			.ok_or_else(|| self.fault(RuntimeCause::StorageLimit))?;
		for request in requests {
			request
				.controls
				.try_reserve_exact(external.len())
				.map_err(|_| self.fault(RuntimeCause::Allocation))?;
			request.controls.extend_from_slice(external);
			request.controls.rotate_right(external.len());
		}
		Ok(())
	}
	pub(super) fn replay(
		&mut self,
		buffer: &[OwnedGate],
		repetitions: usize,
		sink: &mut Sink<'_>,
	) -> VmResult<(), B::Error> {
		if buffer.is_empty() {
			return Ok(());
		}
		let dispatches = buffer
			.len()
			.checked_mul(repetitions)
			.ok_or_else(|| self.fault(RuntimeCause::StepLimit))?;
		self.charge(dispatches)?;
		for _ in 0..repetitions {
			for request in buffer {
				self.dispatch(Cow::Borrowed(request), sink, None)?;
			}
		}
		Ok(())
	}

	pub(super) fn replay_prepared<'a>(
		&mut self,
		requests: impl ExactSizeIterator<Item = (DispatchId, &'a OwnedGate)>,
		sink: &mut Sink<'_>,
	) -> VmResult<(), B::Error> {
		self.charge(requests.len())?;
		for (id, request) in requests {
			self.dispatch(Cow::Borrowed(request), sink, Some(id))?;
		}
		Ok(())
	}

	pub(super) fn dispatch(
		&mut self,
		request: Cow<'_, OwnedGate>,
		sink: &mut Sink<'_>,
		prepared: Option<DispatchId>,
	) -> VmResult<(), B::Error> {
		match sink {
			Sink::Backend => {
				if let QuantumKind::Oracle(capture) = request.kind {
					let apply = B::ORACLE.ok_or_else(|| {
						self.fault(RuntimeCause::InvalidVerifiedProgram("unadmitted oracle"))
					})?;
					apply(
						self.backend,
						OracleRequest {
							capture,
							targets: &request.targets,
							controls: &request.controls,
							adjoint: request.inverse,
						},
					)
					.map_err(|error| self.fault(RuntimeCause::Backend(error)))?;
				} else if let QuantumKind::Builtin(gate) = request.kind {
					let request = GateRequest {
						gate,
						parameters: &request.parameters,
						targets: &request.targets,
						controls: &request.controls,
						inverse: request.inverse,
					};
					if let Some(id) = prepared {
						self.backend.apply_prepared_gate(id, request)
					} else {
						self.backend.apply_gate(request)
					}
					.map_err(|error| self.fault(RuntimeCause::Backend(error)))?;
				}
			}
			Sink::Buffer(buffer) => {
				let bytes =
					gate_storage(&request).ok_or_else(|| self.fault(RuntimeCause::StorageLimit))?;
				let total = self
					.storage_used
					.checked_add(bytes)
					.ok_or_else(|| self.fault(RuntimeCause::StorageLimit))?;
				if total > self.limits.storage_bytes {
					return Err(self.fault(RuntimeCause::StorageLimit));
				}
				buffer
					.requests
					.try_reserve_exact(1)
					.map_err(|_| self.fault(RuntimeCause::Allocation))?;
				let owned = match request {
					Cow::Owned(gate) => gate,
					Cow::Borrowed(gate) => gate
						.copy_for_buffer()
						.map_err(|_| self.fault(RuntimeCause::Allocation))?,
				};
				buffer.requests.push(owned);
				buffer.bytes = buffer
					.bytes
					.checked_add(bytes)
					.ok_or_else(|| self.fault(RuntimeCause::StorageLimit))?;
				self.storage_used = total;
			}
		}
		Ok(())
	}
}
