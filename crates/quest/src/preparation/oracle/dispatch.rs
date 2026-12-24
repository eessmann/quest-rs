//! Admitted oracle dispatch cache with bounded reusable remapping frames.
use crate::preparation::ledger::{Budget, GateRequests, MatrixId, MatrixPool, OracleId};
use crate::{
	Error, Register, RegisterKind, Result,
	execution::{NativeControls, execute_matrix, execute_recipe, quantum_controls},
};
use quest_compile::{GateAction, dispatch_recipe::GateDecomposition, language::vm::QuantumControl};
use std::collections::BTreeMap;

pub(super) enum OracleOp {
	Gate {
		forward: GateDecomposition,
		adjoint: GateDecomposition,
		targets: Vec<usize>,
		controls: Vec<QuantumControl>,
	},
	Numerical {
		variants: BTreeMap<Vec<bool>, MatrixId>,
		targets: Vec<usize>,
		controls: Vec<QuantumControl>,
	},
	Call {
		body: OracleId,
		targets: Vec<usize>,
		controls: Vec<QuantumControl>,
		adjoint: bool,
	},
	Barrier,
}
impl OracleOp {
	// Control signs inherited from a caller are available only at replay.
	// They change the native toggle count, never the decomposition itself.
	pub(super) fn gate(
		action: &GateAction,
		targets: Vec<usize>,
		controls: &[quest_compile::Control],
		gates: &mut GateRequests<'_>,
		budget: &mut Budget,
	) -> Result<Self> {
		Ok(Self::Gate {
			forward: gates.request(action, budget)?,
			adjoint: gates.decomposition(&action.adjoint(), budget)?,
			targets,
			controls: quantum_controls(controls),
		})
	}
}

/// The admitted Rust dispatch of every body, with frames reused across runs.
pub struct OracleCache {
	matrix_count: usize,
	bodies: Vec<Vec<OracleOp>>,
	frames: Vec<Frame>,
	leaf: Leaf,
}
pub(super) struct Frame {
	pub(super) targets: Vec<usize>,
	pub(super) controls: Vec<QuantumControl>,
}
pub(super) struct Leaf {
	pub(super) targets: Vec<i32>,
	pub(super) controls: NativeControls,
	pub(super) profile: Vec<bool>,
}
impl OracleCache {
	pub(super) const fn new(
		matrix_count: usize,
		bodies: Vec<Vec<OracleOp>>,
		frames: Vec<Frame>,
		leaf: Leaf,
	) -> Self {
		Self {
			matrix_count,
			bodies,
			frames,
			leaf,
		}
	}
	pub(super) fn empty() -> Result<Self> {
		Ok(Self {
			matrix_count: 0,
			bodies: Vec::new(),
			frames: Vec::new(),
			leaf: Leaf {
				targets: Vec::new(),
				profile: Vec::new(),
				controls: NativeControls::with_capacity(0, false)?,
			},
		})
	}
	pub(in crate::preparation) fn run<K: RegisterKind>(
		&mut self,
		body: OracleId,
		targets: &[usize],
		controls: &[QuantumControl],
		adjoint: bool,
		register: &mut Register<'_, K>,
		matrices: &MatrixPool,
	) -> Result<()> {
		for &target in targets {
			register.check_qubit(target)?;
		}
		for control in controls {
			register.check_qubit(control.qubit)?;
		}
		execute_body(
			&self.bodies,
			matrices,
			&mut self.frames,
			&mut self.leaf,
			body,
			targets,
			controls,
			adjoint,
			register,
		)
	}
	pub(in crate::preparation) const fn body_count(&self) -> usize {
		self.bodies.len()
	}
	pub(in crate::preparation) const fn matrix_count(&self) -> usize {
		self.matrix_count
	}
}
fn bounded_push<T>(output: &mut Vec<T>, value: T) -> Result<()> {
	if output.len() == output.capacity() {
		return Err(Error::Value("oracle remapping scratch exhausted"));
	}
	output.push(value);
	Ok(())
}
impl Frame {
	fn remap(
		&mut self,
		local: &[usize],
		controls: &[QuantumControl],
		mapping: &[usize],
		inherited: &[QuantumControl],
	) -> Result<()> {
		self.targets.clear();
		self.controls.clear();
		for &target in local {
			bounded_push(
				&mut self.targets,
				*mapping
					.get(target)
					.ok_or(Error::Value("oracle local target"))?,
			)?;
		}
		for &control in inherited {
			bounded_push(&mut self.controls, control)?;
		}
		for control in controls {
			bounded_push(
				&mut self.controls,
				QuantumControl {
					qubit: *mapping
						.get(control.qubit)
						.ok_or(Error::Value("oracle local control"))?,
					positive: control.positive,
				},
			)?;
		}
		Ok(())
	}
}
impl Leaf {
	fn remap(&mut self, frame: &Frame) -> Result<()> {
		self.targets.clear();
		self.profile.clear();
		for target in &frame.targets {
			bounded_push(
				&mut self.targets,
				i32::try_from(*target).map_err(|_| Error::Overflow)?,
			)?;
		}
		for control in &frame.controls {
			bounded_push(&mut self.profile, control.positive)?;
		}
		self.controls.load(
			frame.controls.iter().map(|control| {
				Ok((
					i32::try_from(control.qubit).map_err(|_| Error::Overflow)?,
					control.positive,
				))
			}),
			self.targets.first().copied(),
		)?;
		Ok(())
	}
}
#[expect(
	clippy::too_many_arguments,
	reason = "Recursion borrows disjoint immutable cache and bounded mutable scratch with the live register"
)]
fn execute_body<K: RegisterKind>(
	bodies: &[Vec<OracleOp>],
	matrices: &MatrixPool,
	frames: &mut [Frame],
	leaf: &mut Leaf,
	body: OracleId,
	mapping: &[usize],
	inherited: &[QuantumControl],
	adjoint: bool,
	register: &mut Register<'_, K>,
) -> Result<()> {
	let operations = bodies
		.get(body.index())
		.ok_or(Error::Value("oracle body index"))?;
	let (frame, rest) = frames
		.split_first_mut()
		.ok_or(Error::Value("oracle nesting scratch"))?;
	for position in 0..operations.len() {
		let index = if adjoint {
			operations
				.len()
				.checked_sub(position.saturating_add(1))
				.ok_or(Error::Overflow)?
		} else {
			position
		};
		let operation = operations
			.get(index)
			.ok_or(Error::Value("oracle operation index"))?;
		let (targets, controls) = match operation {
			OracleOp::Gate {
				targets, controls, ..
			}
			| OracleOp::Numerical {
				targets, controls, ..
			}
			| OracleOp::Call {
				targets, controls, ..
			} => (targets.as_slice(), controls.as_slice()),
			OracleOp::Barrier => continue,
		};
		frame.remap(targets, controls, mapping, inherited)?;
		if let OracleOp::Call {
			body,
			adjoint: inner,
			..
		} = operation
		{
			execute_body(
				bodies,
				matrices,
				rest,
				leaf,
				*body,
				&frame.targets,
				&frame.controls,
				adjoint ^ inner,
				register,
			)?;
			continue;
		}
		leaf.remap(frame)?;
		match operation {
			OracleOp::Gate {
				forward,
				adjoint: inverse,
				..
			} => {
				let recipe = if adjoint { inverse } else { forward };
				let bound = recipe.with_zero_controls(leaf.controls.zeros.len())?;
				execute_recipe(register, &bound, &leaf.targets, &leaf.controls)?;
			}
			OracleOp::Numerical { variants, .. } => {
				let id = *variants
					.get(&leaf.profile)
					.ok_or(Error::Value("unprepared oracle control profile"))?;
				for &wire in &leaf.controls.wires {
					bounded_push(&mut leaf.targets, wire)?;
				}
				if leaf.targets.is_empty() {
					bounded_push(&mut leaf.targets, 0)?;
				}
				execute_matrix(matrices.get(id)?, register, &leaf.targets, adjoint)?;
			}
			OracleOp::Call { .. } | OracleOp::Barrier => {
				return Err(Error::Value("oracle dispatch invariant"));
			}
		}
	}
	Ok(())
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::values::reserve_vec;
	use googletest::prelude::*;

	#[gtest]
	fn remapping_reuses_storage_and_rejects_unadmitted_growth() -> googletest::Result<()> {
		let mut frame = Frame {
			targets: reserve_vec(3)?,
			controls: reserve_vec(3)?,
		};
		let targets = frame.targets.as_ptr();
		let controls = frame.controls.as_ptr();
		for _ in 0..100 {
			frame.remap(
				&[1, 0],
				&[QuantumControl {
					qubit: 2,
					positive: false,
				}],
				&[2, 0, 1],
				&[],
			)?;
			expect_eq!(&frame.targets, &vec![0, 2]);
			expect_eq!(frame.targets.as_ptr(), targets);
			expect_eq!(frame.controls.as_ptr(), controls);
		}
		expect_true!(frame.remap(&[0, 1, 2, 0], &[], &[0, 1, 2], &[]).is_err());
		Ok(())
	}
}
