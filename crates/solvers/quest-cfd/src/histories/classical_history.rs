//! Bounded dense reference for the stored history; never a quantum fallback.
use crate::{
	CfdError,
	histories::{history::HistorySystem, lu},
};
use quest_numerics::{Complex64, SparseLimits};
/// Independent classical-reference admission, separate from quantum execution.
#[derive(Clone, Copy, Debug)]
pub struct ReferenceBudget {
	pub max_dimension: usize,
	pub max_bytes: usize,
	pub max_work: usize,
	pub relative_residual: f64,
}
impl Default for ReferenceBudget {
	fn default() -> Self {
		Self {
			max_dimension: 512,
			max_bytes: 128 * 1024 * 1024,
			max_work: 1_073_741_824,
			relative_residual: 1e-10,
		}
	}
}
/// Executed dense reference with its measured sparse residual and modeled cost.
#[derive(Clone, Debug, serde::Serialize)]
pub struct HistoryReference {
	pub status: String,
	#[serde(skip)]
	pub solution: Vec<Complex64>,
	pub relative_residual: f64,
	/// Includes the borrowed history, padded `faer` column capacities, permutation
	/// buffers, and peak `dyn_stack` scratch. Excludes allocator bookkeeping and
	/// `faer`/`gemm`'s lazily initialized thread-local `L2_SLAB` packing buffer
	/// used above `recursion_threshold` (16).
	pub modeled_peak_bytes: usize,
	pub modeled_work: usize,
}
/// Sequential `faer` partial-pivoting LU solve of the directly stored complex history.
///
/// This explicitly bounded independent validation path forms a dense matrix.
/// It supplies no singular-value or forward-error certificate, and is never
/// called as a fallback by the quantum solver. Original sparse entries are used
/// for an independent measured residual after elimination.
///
/// [`HistoryReference::modeled_peak_bytes`] accounts for padded `faer` column
/// capacities, permutation arrays, and `dyn_stack` scratch; `gemm`'s lazily
/// initialized thread-local `L2_SLAB` packing buffer (used above
/// `PartialPivLuParams::recursion_threshold` = 16) is excluded.
/// # Errors
/// Rejects dimension, simultaneous storage/work, singular pivots, nonfinite
/// arithmetic and measured residual failure before returning a solution.
pub fn solve_reference(
	history: &HistorySystem,
	budget: ReferenceBudget,
) -> Result<HistoryReference, CfdError> {
	const VEC_HEADERS: usize = 4 * size_of::<Vec<Complex64>>();
	let n = history.operator().rows();
	if n == 0
		|| n > budget.max_dimension
		|| n > 2048
		|| !budget.relative_residual.is_finite()
		|| budget.relative_residual <= 0.
		|| budget.relative_residual >= 1.
	{
		return Err(CfdError::InvalidInput(
			"classical history dimension/tolerance admission",
		));
	}
	let square = n.checked_mul(n).ok_or(CfdError::InvalidInput(
		"classical history dimension overflow",
	))?;
	let work = square
		.checked_mul(n)
		.and_then(|x| x.checked_mul(8))
		.and_then(|x| x.checked_add(history.operator().nnz().checked_mul(16)?))
		.ok_or(CfdError::InvalidInput("classical history work overflow"))?;
	let lu_plan = lu::LuPlan::solve(n)?;
	let peak = lu_plan
		.bytes()
		.checked_add(history.retained_bytes()?)
		.and_then(|x| x.checked_add(VEC_HEADERS))
		.ok_or(CfdError::InvalidInput("classical history storage overflow"))?;
	if work > budget.max_work || peak > budget.max_bytes {
		return Err(CfdError::InvalidInput(
			"classical history work/storage budget",
		));
	}
	let solution = lu::solve(history.operator(), history.rhs(), lu_plan)?;
	let applied = history.operator().matvec(
		&solution,
		SparseLimits {
			max_dimension: budget.max_dimension,
			max_entries: history.operator().nnz(),
			max_bytes: budget
				.max_bytes
				.checked_sub(
					history
						.retained_bytes()?
						.checked_sub(history.operator().retained_bytes()?)
						.ok_or(CfdError::InvalidInput("classical history accounting"))?,
				)
				.ok_or(CfdError::InvalidInput("classical history accounting"))?,
			max_work: budget.max_work,
		},
	)?;
	let rhs_norm = history.rhs().iter().fold(0_f64, |s, z| s.hypot(z.norm()));
	#[allow(
		clippy::arithmetic_side_effects,
		reason = "Measured binary64 residual norm checks finiteness immediately below"
	)]
	let residual = applied
		.iter()
		.zip(history.rhs())
		.fold(0_f64, |s, (a, b)| s.hypot((*a - *b).norm()));
	let relative = if rhs_norm == 0. {
		residual
	} else {
		residual / rhs_norm
	};
	if !relative.is_finite() || relative > budget.relative_residual {
		return Err(CfdError::Assembly(
			"classical history residual exceeds tolerance",
		));
	}
	Ok(HistoryReference {status:"bounded dense classical history reference; no quantum execution or spectral certificate".into(),solution,relative_residual:relative,modeled_peak_bytes:peak,modeled_work:work})
}
