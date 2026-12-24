//! Native matrix admission, staged uploads and controlled execution.
#[cfg(feature = "qsvt")]
use crate::Complex64;
use crate::{
	Error, Result,
	error::BackendResult,
	register::{Register, RegisterKind},
};
use cxx::UniquePtr;
use quest_compile::dispatch_recipe::MatrixRecipe;

/// Numerical evidence must meet the frozen native validation threshold before allocation.
pub fn admit_native_unitary(matrix: &quest_compile::NumericalOperator, epsilon: f64) -> Result<()> {
	if !matrix.is_diagonal()
		&& let Some(evidence) = matrix.unitary_evidence()
		&& (!epsilon.is_finite() || epsilon < 0.0 || evidence.residual() > epsilon)
	{
		return Err(Error::Value(
			"unitary evidence exceeds native validation epsilon",
		));
	}
	Ok(())
}

#[derive(Clone, Copy)]
pub struct MatrixDispatch<'a> {
	pub(crate) pair: &'a NativeMatrix,
	pub(crate) states: &'a [i32],
}
pub enum NativeMatrix {
	Dense {
		forward: UniquePtr<quest_sys::CompMatr>,
		adjoint: UniquePtr<quest_sys::CompMatr>,
		qubits: usize,
	},
	UnitaryDense {
		forward: UniquePtr<quest_sys::CompMatr>,
		adjoint: UniquePtr<quest_sys::CompMatr>,
		target_count: usize,
	},
	Diagonal {
		forward: UniquePtr<quest_sys::DiagMatr>,
		adjoint: UniquePtr<quest_sys::DiagMatr>,
		qubits: usize,
	},
}

/// Both row-major transfers and all conversions are prepared before collective
/// commit. Materialization only creates and fills the two native handles.
pub struct MatrixUpload {
	forward: Vec<quest_sys::QuestComplex>,
	adjoint: Vec<quest_sys::QuestComplex>,
	qubits: usize,
	width: i32,
	dimension: i64,
	diagonal: bool,
	native_controls: bool,
}
impl MatrixUpload {
	pub(crate) fn new(recipe: MatrixRecipe<'_>) -> Result<Self> {
		let dim = recipe.native_dimension();
		let entries = if recipe.is_diagonal() {
			dim
		} else {
			dim.checked_mul(dim).ok_or(Error::Overflow)?
		};
		let mut forward = crate::values::matrix_buffer(entries)?;
		let mut adjoint = crate::values::matrix_buffer(entries)?;
		let mut push = |row, col| {
			let v = recipe.value(row, col);
			forward.push(quest_sys::QuestComplex { re: v.re, im: v.im });
			let v = recipe.adjoint_value(row, col);
			adjoint.push(quest_sys::QuestComplex { re: v.re, im: v.im });
		};
		for row in 0..dim {
			if recipe.is_diagonal() {
				push(row, row);
			} else {
				for col in 0..dim {
					push(row, col);
				}
			}
		}
		Ok(Self {
			forward,
			adjoint,
			qubits: usize::try_from(dim.ilog2()).map_err(|_| Error::Overflow)?,
			width: i32::try_from(dim.ilog2()).map_err(|_| Error::Overflow)?,
			dimension: i64::try_from(dim).map_err(|_| Error::Overflow)?,
			diagonal: recipe.is_diagonal(),
			native_controls: recipe.uses_native_controls(),
		})
	}
	pub(crate) fn materialize(&self) -> Result<NativeMatrix> {
		let qubits = self.qubits;
		if self.diagonal {
			let upload = |values| -> Result<_> {
				let mut native = quest_sys::create_diag_matr(self.width)
					.context("allocating native diagonal")?;
				quest_sys::set_diag_matr(native.pin_mut(), values)
					.context("transferring native diagonal")?;
				Ok(native)
			};
			return Ok(NativeMatrix::Diagonal {
				forward: upload(&self.forward)?,
				adjoint: upload(&self.adjoint)?,
				qubits,
			});
		}
		let forward = upload_dense(&self.forward, self.width, self.dimension)?;
		let adjoint = upload_dense(&self.adjoint, self.width, self.dimension)?;
		Ok(if self.native_controls {
			NativeMatrix::UnitaryDense {
				forward,
				adjoint,
				target_count: qubits,
			}
		} else {
			NativeMatrix::Dense {
				forward,
				adjoint,
				qubits,
			}
		})
	}
}
pub fn execute_matrix<K: RegisterKind>(
	MatrixDispatch { pair, states }: MatrixDispatch<'_>,
	register: &mut Register<'_, K>,
	targets: &[i32],
	inverse: bool,
) -> Result<()> {
	match pair {
		NativeMatrix::Dense {
			forward,
			adjoint,
			qubits,
		} => {
			if targets.len() != *qubits {
				return Err(Error::Value("numerical operator target count"));
			}
			let (forward, adjoint) = if inverse {
				(adjoint, forward)
			} else {
				(forward, adjoint)
			};
			quest_sys::leftapply_comp_matr(register.pin(), targets, forward)
				.context("applying numerical operator")?;
			if register.is_density() {
				quest_sys::rightapply_comp_matr(register.pin(), targets, adjoint)
					.context("applying numerical adjoint to density")?;
			}
		}
		NativeMatrix::UnitaryDense {
			forward,
			adjoint,
			target_count,
		} => {
			let target_wires = targets
				.get(..*target_count)
				.ok_or(Error::Value("unitary target count"))?;
			let control_wires = targets
				.get(*target_count..)
				.ok_or(Error::Value("unitary control count"))?;
			if control_wires.len() != states.len() {
				return Err(Error::Value("unitary signed control count"));
			}
			for (index, &wire) in targets.iter().enumerate() {
				register.check_qubit(usize::try_from(wire).map_err(|_| Error::Overflow)?)?;
				if targets.get(..index).ok_or(Error::Overflow)?.contains(&wire) {
					return Err(Error::Value("unitary controls and targets overlap"));
				}
			}
			crate::native_admission::admit_dense_partition(
				register.deployment().local_amplitudes(),
				*target_count,
			)?;
			let matrix = if inverse { adjoint } else { forward };
			if states.is_empty() {
				quest_sys::apply_comp_matr(register.pin(), target_wires, matrix)
			} else {
				quest_sys::apply_multi_state_controlled_comp_matr(
					register.pin(),
					control_wires,
					states,
					target_wires,
					matrix,
				)
			}
			.context("applying individually admitted controlled unitary")?;
		}
		NativeMatrix::Diagonal {
			forward,
			adjoint,
			qubits,
		} => {
			if targets.len() != *qubits {
				return Err(Error::Value("diagonal operator target count"));
			}
			let (forward, adjoint) = if inverse {
				(adjoint, forward)
			} else {
				(forward, adjoint)
			};
			quest_sys::leftapply_diag_matr(register.pin(), targets, forward)
				.context("applying diagonal operator")?;
			if register.is_density() {
				quest_sys::rightapply_diag_matr(register.pin(), targets, adjoint)
					.context("applying diagonal adjoint to density")?;
			}
		}
	}
	Ok(())
}
#[cfg(feature = "qsvt")]
pub fn native_matrix<T: faer::traits::Conjugate<Canonical = Complex64>>(
	view: faer::MatRef<'_, T>,
) -> Result<UniquePtr<quest_sys::CompMatr>> {
	let values = crate::register::pack_matrix(view)?;
	upload_dense(
		&values,
		i32::try_from(view.nrows().ilog2()).map_err(|_| Error::Overflow)?,
		i64::try_from(view.nrows()).map_err(|_| Error::Overflow)?,
	)
}
fn upload_dense(
	values: &[quest_sys::QuestComplex],
	width: i32,
	dimension: i64,
) -> Result<UniquePtr<quest_sys::CompMatr>> {
	let mut native = quest_sys::create_comp_matr(width).context("allocating native matrix")?;
	quest_sys::set_comp_matr_flat(native.pin_mut(), values, dimension)
		.context("transferring row-major matrix")?;
	Ok(native)
}
