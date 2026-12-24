//! Control profiles and reusable native control scratch buffers.
use crate::{Error, Result, values::reserve_vec};
use quest_compile::{Control, ControlState, language::vm::QuantumControl};

/// Each control's signed state, in order: the control profile of a matrix variant.
pub fn control_profile(controls: &[Control]) -> Vec<bool> {
	controls
		.iter()
		.map(|control| control.state() == ControlState::One)
		.collect()
}

/// Each control as the interpreter's signed control.
pub fn quantum_controls(controls: &[Control]) -> Vec<QuantumControl> {
	controls
		.iter()
		.map(|control| QuantumControl {
			qubit: control.qubit().index(),
			positive: control.state() == ControlState::One,
		})
		.collect()
}

pub struct NativeControls {
	pub(crate) wires: Vec<i32>,
	pub(crate) states: Vec<i32>,
	pub(crate) zeros: Vec<usize>,
	pub(crate) phase_targets: Vec<i32>,
}
impl NativeControls {
	#[cfg(any(feature = "qsvt", all(feature = "mpi", quest_native_mpi)))]
	pub(super) fn new(controls: &[Control], target: Option<i32>) -> Result<Self> {
		let mut result = Self::with_capacity(controls.len(), target.is_some())?;
		result.load(
			controls.iter().map(|control| {
				Ok((
					i32::try_from(control.qubit().index()).map_err(|_| Error::Overflow)?,
					control.state() == ControlState::One,
				))
			}),
			target,
		)?;
		Ok(result)
	}
	pub(crate) fn with_capacity(count: usize, extra_target: bool) -> Result<Self> {
		Ok(Self {
			wires: reserve_vec(count)?,
			states: reserve_vec(count)?,
			zeros: reserve_vec(count)?,
			phase_targets: reserve_vec(
				count
					.checked_add(usize::from(extra_target))
					.ok_or(Error::Overflow)?,
			)?,
		})
	}
	/// Reuse admitted scratch; never allocate while dispatching an instruction.
	pub(crate) fn load(
		&mut self,
		controls: impl Iterator<Item = Result<(i32, bool)>>,
		target: Option<i32>,
	) -> Result<()> {
		self.wires.clear();
		self.states.clear();
		self.zeros.clear();
		self.phase_targets.clear();
		for control in controls {
			let (wire, positive) = control?;
			let index = usize::try_from(wire).map_err(|_| Error::Overflow)?;
			if self.wires.len() == self.wires.capacity()
				|| self.states.len() == self.states.capacity()
				|| self.phase_targets.len() == self.phase_targets.capacity()
				|| (!positive && self.zeros.len() == self.zeros.capacity())
			{
				return Err(Error::Value("control scratch capacity exceeded"));
			}
			self.wires.push(wire);
			self.states.push(i32::from(positive));
			self.phase_targets.push(wire);
			if !positive {
				self.zeros.push(index);
			}
		}
		if let Some(target) = target {
			if self.phase_targets.len() == self.phase_targets.capacity() {
				return Err(Error::Value("phase scratch capacity exceeded"));
			}
			self.phase_targets.push(target);
		}
		Ok(())
	}
}
