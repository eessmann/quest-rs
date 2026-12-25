//! Independent complex-amplitude replay on small circuits.
use num_complex::Complex64 as C;
use quest_compile::{BoundGate, ControlState, Error, Instruction, Operation, RegionPlan};
use std::f64::consts::{FRAC_PI_2, PI};

// Independent scalar oracle. The tested faer realization/product code is never
// used for the original gate path; basis wiring and amplitudes are explicit.
#[expect(
	clippy::arithmetic_side_effects,
	reason = "Independent floating point fixtures and bounded test indices cannot overflow integers"
)]
fn scalar_gate(gate: &BoundGate) -> quest_compile::Result<Vec<Vec<C>>> {
	let zero = C::new(0.0, 0.0);
	let one = C::new(1.0, 0.0);
	let imaginary = C::new(0.0, 1.0);
	Ok(match gate {
		BoundGate::X => vec![vec![zero, one], vec![one, zero]],
		BoundGate::Y => vec![vec![zero, -imaginary], vec![imaginary, zero]],
		BoundGate::Z => vec![vec![one, zero], vec![zero, -one]],
		BoundGate::H => {
			let h = one / 2.0f64.sqrt();
			vec![vec![h, h], vec![h, -h]]
		}
		BoundGate::S => vec![vec![one, zero], vec![zero, imaginary]],
		BoundGate::Sdg => vec![vec![one, zero], vec![zero, -imaginary]],
		BoundGate::Rx(a) => {
			let cosine = C::new((a / 2.0).cos(), 0.0);
			let sine = -imaginary * (a / 2.0).sin();
			vec![vec![cosine, sine], vec![sine, cosine]]
		}
		BoundGate::Ry(a) => {
			let cosine = C::new((a / 2.0).cos(), 0.0);
			let sine = C::new((a / 2.0).sin(), 0.0);
			vec![vec![cosine, -sine], vec![sine, cosine]]
		}
		// U(π/2, 0, π) is exp(iπ/4) H in this language.
		BoundGate::U { theta, phi, lambda }
			if (*theta - FRAC_PI_2).abs() < 1e-14
				&& phi.abs() < 1e-14
				&& (*lambda - PI).abs() < 1e-14 =>
		{
			let h = C::new(0.5, 0.5);
			vec![vec![h, h], vec![h, -h]]
		}
		BoundGate::Rz(a) => vec![
			vec![(-imaginary * (a / 2.0)).exp(), zero],
			vec![zero, (imaginary * (a / 2.0)).exp()],
		],
		BoundGate::Phase(a) => vec![vec![one, zero], vec![zero, (imaginary * a).exp()]],
		_ => return Err(Error::NotUnitary),
	})
}
#[allow(dead_code)]
pub fn scalar_run(plan: &RegionPlan, state: Vec<C>) -> quest_compile::Result<Vec<C>> {
	scalar_run_instructions(plan.instructions(), state)
}

#[expect(
	clippy::arithmetic_side_effects,
	reason = "Independent floating point fixtures and bounded test indices cannot overflow integers"
)]
pub fn scalar_run_instructions(
	instructions: &[Instruction],
	mut state: Vec<C>,
) -> quest_compile::Result<Vec<C>> {
	for instruction in instructions {
		let (targets, controls, matrix) = match instruction.operation() {
			Operation::Gate {
				gate,
				targets,
				controls,
			} => (targets, controls, scalar_gate(gate)?),
			Operation::Numerical {
				matrix,
				targets,
				controls,
			} => (
				targets,
				controls,
				(0..matrix.dimension())
					.map(|r| {
						(0..matrix.dimension())
							.map(|c| matrix.view()[(r, c)])
							.collect()
					})
					.collect(),
			),
			Operation::GlobalPhase { radians, controls } => {
				for (index, x) in state.iter_mut().enumerate() {
					if controls.iter().all(|c| {
						((index >> c.qubit().index()) & 1)
							== usize::from(c.state() == ControlState::One)
					}) {
						*x *= C::new(0.0, *radians).exp();
					}
				}
				continue;
			}
			Operation::Barrier { .. } => continue,
			_ => return Err(Error::NotUnitary),
		};
		let mask = targets.iter().fold(0usize, |m, q| m | (1 << q.index()));
		for base in 0..state.len() {
			if base & mask != 0
				|| !controls.iter().all(|c| {
					((base >> c.qubit().index()) & 1) == usize::from(c.state() == ControlState::One)
				}) {
				continue;
			}
			let indices = (0..matrix.len())
				.map(|local| {
					targets.iter().enumerate().fold(base, |index, (bit, q)| {
						index | (((local >> bit) & 1) << q.index())
					})
				})
				.collect::<Vec<_>>();
			let input = indices
				.iter()
				.map(|&index| state.get(index).copied().ok_or(Error::InvalidId))
				.collect::<quest_compile::Result<Vec<_>>>()?;
			for (row, &index) in indices.iter().enumerate() {
				*state.get_mut(index).ok_or(Error::InvalidId)? = matrix
					.get(row)
					.ok_or(Error::InvalidId)?
					.iter()
					.zip(&input)
					.map(|(m, x)| m * x)
					.sum();
			}
		}
	}
	Ok(state)
}

/// Maximum entry error and the input column exposing it. Compare complex
/// amplitudes directly so a common or controlled phase shift is observable.
#[allow(dead_code)]
pub fn worst_column(
	before: &RegionPlan,
	after: &RegionPlan,
) -> quest_compile::Result<(f64, usize)> {
	if before.num_qubits() != after.num_qubits() {
		return Err(Error::MatrixDimension);
	}
	worst_column_instructions(
		before.num_qubits(),
		before.instructions(),
		after.instructions(),
	)
}

/// Maximum entry error comparing raw instruction slices directly (works for
/// `RegionPlan`, terminal `FusedRegion`, and terminal `TargetRegion`).
pub fn worst_column_instructions(
	width: usize,
	before: &[Instruction],
	after: &[Instruction],
) -> quest_compile::Result<(f64, usize)> {
	if width > 4 {
		return Err(Error::MatrixDimension);
	}
	let dimension = 1usize << width;
	let mut worst = (0.0, 0);
	for column in 0..dimension {
		let mut state = vec![C::default(); dimension];
		*state.get_mut(column).ok_or(Error::InvalidId)? = C::new(1.0, 0.0);
		let expected = scalar_run_instructions(before, state.clone())?;
		let observed = scalar_run_instructions(after, state)?;
		for (a, b) in expected.into_iter().zip(observed) {
			let error = std::ops::Sub::sub(a, b).norm();
			if !error.is_finite() {
				return Err(Error::NonFinite);
			}
			if error > worst.0 {
				worst = (error, column);
			}
		}
	}
	Ok(worst)
}
