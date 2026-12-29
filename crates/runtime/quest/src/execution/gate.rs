//! Lower an action once its operands are known and execute the resulting
//! `QuEST` calls in recipe order. Static gates own their admitted operands.
use super::NativeControls;
use crate::{
	Error, Register, RegisterKind, Result, error::BackendResult, preparation::Requests,
	values::reserve_vec,
};
use quest_compile::{
	GateAction,
	dispatch_recipe::{DispatchStep, GateDecomposition, GateRecipe, NativeDispatch, PrimitiveGate},
	language::vm::GateRequest,
};

#[cfg(all(test, feature = "mpi", quest_native_mpi))]
thread_local! {
	static DISPATCHES: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

/// Observe completed native gate calls on this test's driver thread.
#[cfg(all(test, feature = "mpi", quest_native_mpi))]
pub(crate) fn count_dispatches<T>(run: impl FnOnce() -> T) -> (T, usize) {
	let previous = DISPATCHES.replace(Some(0));
	let result = run();
	let count = DISPATCHES.replace(previous).unwrap_or_default();
	(result, count)
}

pub(super) struct StaticGate {
	decomposition: GateDecomposition,
	targets: Vec<i32>,
	controls: NativeControls,
}

impl StaticGate {
	/// Heap buffers only. The enclosing slot already includes the decomposition handle.
	pub(super) fn operand_bytes(targets: usize, controls: usize) -> Result<usize> {
		// NativeControls reserves wires, states, phase targets and zero indices.
		let control_bytes = controls
			.checked_mul(const { 3 * size_of::<i32>() + size_of::<usize>() })
			.ok_or(Error::Overflow)?;
		targets
			.checked_add(usize::from(targets != 0))
			.and_then(|n| n.checked_mul(size_of::<i32>()))
			.and_then(|n| n.checked_add(control_bytes))
			.ok_or(Error::Overflow)
	}

	pub(super) fn new(
		requests: &mut Requests<'_>,
		action: &GateAction,
		targets: Vec<i32>,
		controls: NativeControls,
	) -> Result<Self> {
		Ok(Self {
			decomposition: requests.gate(action)?,
			targets,
			controls,
		})
	}

	pub(super) fn prepare(
		requests: &mut Requests<'_>,
		request: GateRequest<'_>,
		qubits: usize,
	) -> Result<Self> {
		let check = |wire: usize| {
			if wire >= qubits {
				return Err(Error::RegisterMismatch);
			}
			i32::try_from(wire).map_err(|_| Error::Overflow)
		};
		let mut targets = reserve_vec(request.targets.len())?;
		for &wire in request.targets {
			targets.push(check(wire)?);
		}
		let mut controls =
			NativeControls::with_capacity(request.controls.len(), !targets.is_empty())?;
		controls.load(
			request
				.controls
				.iter()
				.map(|control| Ok((check(control.qubit)?, control.positive))),
			targets.first().copied(),
		)?;
		Self::new(requests, &request.action()?, targets, controls)
	}

	pub(super) fn execute<K: RegisterKind>(&self, register: &mut Register<'_, K>) -> Result<()> {
		let recipe = self
			.decomposition
			.with_zero_controls(self.controls.zeros.len())?;
		execute_recipe(register, &recipe, &self.targets, &self.controls)
	}
}

/// Dynamic calls borrow the interpreter's reusable operand scratch.
pub fn apply_action<K: RegisterKind>(
	register: &mut Register<'_, K>,
	action: GateAction,
	targets: &[i32],
	controls: &NativeControls,
) -> Result<()> {
	let recipe = GateRecipe::lower(action, controls.zeros.len())?;
	execute_recipe(register, &recipe, targets, controls)
}

pub fn execute_recipe<K: RegisterKind>(
	register: &mut Register<'_, K>,
	recipe: &GateRecipe,
	targets: &[i32],
	controls: &NativeControls,
) -> Result<()> {
	if recipe.zero_controls() != controls.zeros.len() {
		return Err(Error::Value("gate recipe control profile mismatch"));
	}
	for dispatch in recipe.dispatches() {
		match dispatch {
			NativeDispatch::ToggleZero(index) => {
				let wire = controls
					.zeros
					.get(index)
					.ok_or(Error::Value("missing negative control"))?;
				register.x(*wire)?;
			}
			NativeDispatch::Apply(DispatchStep::Native(gate)) => {
				apply_primitive(register, gate, targets, controls)?;
			}
			NativeDispatch::Apply(DispatchStep::PhaseGate(angle)) => {
				quest_sys::apply_multi_qubit_phase_shift(
					register.pin(),
					&controls.phase_targets,
					angle,
				)
				.context("applying phase gate")?;
			}
			NativeDispatch::Apply(DispatchStep::ScalarPhase(angle))
				if controls.wires.is_empty() =>
			{
				quest_sys::apply_global_phase(register.pin(), angle)
					.context("applying global phase")?;
			}
			NativeDispatch::Apply(DispatchStep::ScalarPhase(angle)) => {
				quest_sys::apply_multi_qubit_phase_shift(register.pin(), &controls.wires, angle)
					.context("applying controlled phase")?;
			}
		}
		#[cfg(all(test, feature = "mpi", quest_native_mpi))]
		if let Some(count) = DISPATCHES.get() {
			DISPATCHES.set(Some(count.saturating_add(1)));
		}
	}
	Ok(())
}

fn apply_primitive<K: RegisterKind>(
	register: &mut Register<'_, K>,
	gate: PrimitiveGate,
	targets: &[i32],
	controls: &NativeControls,
) -> Result<()> {
	let qs = &controls.wires;
	let states = &controls.states;
	let t = *targets.first().ok_or(Error::Value("missing gate target"))?;
	let result = match gate {
		PrimitiveGate::H if controls.wires.is_empty() => {
			quest_sys::apply_hadamard(register.pin(), t)
		}
		PrimitiveGate::H => {
			quest_sys::apply_multi_state_controlled_hadamard(register.pin(), qs, states, t)
		}
		PrimitiveGate::X if controls.wires.is_empty() => {
			quest_sys::apply_pauli_x(register.pin(), t)
		}
		PrimitiveGate::X => {
			quest_sys::apply_multi_state_controlled_pauli_x(register.pin(), qs, states, t)
		}
		PrimitiveGate::Y if controls.wires.is_empty() => {
			quest_sys::apply_pauli_y(register.pin(), t)
		}
		PrimitiveGate::Y => {
			quest_sys::apply_multi_state_controlled_pauli_y(register.pin(), qs, states, t)
		}
		PrimitiveGate::Z if controls.wires.is_empty() => {
			quest_sys::apply_pauli_z(register.pin(), t)
		}
		PrimitiveGate::Z => {
			quest_sys::apply_multi_state_controlled_pauli_z(register.pin(), qs, states, t)
		}
		PrimitiveGate::Rx(a) if controls.wires.is_empty() => {
			quest_sys::apply_rotate_x(register.pin(), t, a)
		}
		PrimitiveGate::Rx(a) => {
			quest_sys::apply_multi_state_controlled_rotate_x(register.pin(), qs, states, t, a)
		}
		PrimitiveGate::Ry(a) if controls.wires.is_empty() => {
			quest_sys::apply_rotate_y(register.pin(), t, a)
		}
		PrimitiveGate::Ry(a) => {
			quest_sys::apply_multi_state_controlled_rotate_y(register.pin(), qs, states, t, a)
		}
		PrimitiveGate::Rz(a) if controls.wires.is_empty() => {
			quest_sys::apply_rotate_z(register.pin(), t, a)
		}
		PrimitiveGate::Rz(a) => {
			quest_sys::apply_multi_state_controlled_rotate_z(register.pin(), qs, states, t, a)
		}
		PrimitiveGate::Swap if controls.wires.is_empty() => quest_sys::apply_swap(
			register.pin(),
			t,
			*targets.get(1).ok_or(Error::Value("missing swap target"))?,
		),
		PrimitiveGate::Swap => quest_sys::apply_multi_state_controlled_swap(
			register.pin(),
			qs,
			states,
			t,
			*targets.get(1).ok_or(Error::Value("missing swap target"))?,
		),
	};
	result.context("applying standard gate")
}
