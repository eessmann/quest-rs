//! Sequential `faer` partial-pivoting LU helper for stored-history references.
//!
//! All factorizations, solves, and inversions run with `Par::Seq` and
//! `Spec::default()`, using fallible matrix, permutation, and `dyn_stack`
//! scratch allocations.
//!
//! # Memory Accounting Caveat (`gemm` `L2_SLAB`)
//! [`LuPlan::bytes`] models every caller-owned allocation explicitly: padded
//! `faer` column capacities from [`faer::linalg::temp_mat_scratch`], the
//! `perm`/`perm_inv` index buffers, and the peak `dyn_stack` scratch across
//! factorization and solve/inversion. Above `faer`'s
//! `PartialPivLuParams::recursion_threshold` (16), or whenever `faer` invokes
//! `gemm`, `gemm-common` additionally lazily initializes a per-thread
//! thread-local `L2_SLAB` packing buffer sized to the CPU's L2 cache. That
//! ambient thread-local slab is shared across calls and is not included in
//! [`LuPlan::bytes`].
use crate::CfdError;
use faer::{
	Mat, Par, Spec,
	dyn_stack::{MemBuffer, MemStack, StackReq},
	linalg::{
		lu::partial_pivoting::{
			factor::{lu_in_place, lu_in_place_scratch},
			inverse::{inverse as faer_inverse, inverse_scratch},
			solve::{solve_in_place, solve_in_place_scratch},
		},
		temp_mat_scratch,
	},
	perm::PermRef,
};
use quest_numerics::{Complex64, SparseMatrix};

/// Admitted workspace plan for one sequential partial-pivoting LU operation.
#[derive(Clone, Copy, Debug)]
pub(super) struct LuPlan {
	factor_scratch: StackReq,
	op_scratch: StackReq,
	bytes: usize,
}

fn layout_size(req: StackReq, error: &'static str) -> Result<usize, CfdError> {
	req.layout()
		.map(|layout| layout.size())
		.map_err(|_| CfdError::InvalidInput(error))
}

fn build_plan(
	n: usize,
	extra_mat: (usize, usize),
	op_scratch: StackReq,
	error: &'static str,
) -> Result<LuPlan, CfdError> {
	let factor_scratch = lu_in_place_scratch::<usize, Complex64>(n, n, Par::Seq, Spec::default());
	let lu_bytes = layout_size(temp_mat_scratch::<Complex64>(n, n), error)?;
	let extra_bytes = layout_size(
		temp_mat_scratch::<Complex64>(extra_mat.0, extra_mat.1),
		error,
	)?;
	let perm_bytes = n
		.checked_mul(2)
		.and_then(|count| count.checked_mul(size_of::<usize>()))
		.ok_or(CfdError::InvalidInput(error))?;
	let scratch_bytes = layout_size(factor_scratch, error)?.max(layout_size(op_scratch, error)?);
	let bytes = lu_bytes
		.checked_add(extra_bytes)
		.and_then(|total| total.checked_add(perm_bytes))
		.and_then(|total| total.checked_add(scratch_bytes))
		.ok_or(CfdError::InvalidInput(error))?;
	if isize::try_from(bytes).is_err() {
		return Err(CfdError::InvalidInput(error));
	}
	Ok(LuPlan {
		factor_scratch,
		op_scratch,
		bytes,
	})
}

impl LuPlan {
	/// Plan padded matrix, permutation, and scratch bytes for an `n × n` solve.
	///
	/// # Errors
	/// Rejects layout or byte-accounting overflow.
	pub(super) fn solve(n: usize) -> Result<Self, CfdError> {
		let op_scratch = solve_in_place_scratch::<usize, Complex64>(n, 1, Par::Seq);
		build_plan(n, (n, 1), op_scratch, "classical history storage overflow")
	}

	/// Plan padded matrix, permutation, and scratch bytes for an `n × n` inverse.
	///
	/// # Errors
	/// Rejects layout or byte-accounting overflow.
	pub(super) fn inverse(n: usize) -> Result<Self, CfdError> {
		let op_scratch = inverse_scratch::<usize, Complex64>(n, Par::Seq);
		build_plan(n, (n, n), op_scratch, "reference spectral storage overflow")
	}

	/// Modeled peak bytes for the caller-owned `faer` buffers and scratch.
	///
	/// Excludes `gemm`'s lazily initialized thread-local `L2_SLAB` packing buffer.
	pub(super) const fn bytes(&self) -> usize {
		self.bytes
	}
}

fn allocate_mat(rows: usize, cols: usize, error: &'static str) -> Result<Mat<Complex64>, CfdError> {
	let mut mat = Mat::new();
	mat.try_reserve(rows, cols)
		.map_err(|_| CfdError::InvalidInput(error))?;
	mat.resize_with(rows, cols, |_, _| Complex64::new(0.0, 0.0));
	Ok(mat)
}

fn allocate_indices(len: usize, error: &'static str) -> Result<Vec<usize>, CfdError> {
	let mut out = Vec::new();
	out.try_reserve_exact(len)
		.map_err(|_| CfdError::InvalidInput(error))?;
	out.resize(len, 0);
	Ok(out)
}

const fn is_finite(value: Complex64) -> bool {
	value.re.is_finite() && value.im.is_finite()
}

fn load_operator(operator: &SparseMatrix, error: &'static str) -> Result<Mat<Complex64>, CfdError> {
	let n = operator.rows();
	if n == 0 || operator.cols() != n {
		return Err(CfdError::InvalidInput(error));
	}
	let mut lu = allocate_mat(n, n, error)?;
	for (row, col, value) in operator.entries() {
		if row >= n || col >= n || !is_finite(value) {
			return Err(CfdError::InvalidInput(error));
		}
		*lu.get_mut(row, col) = value;
	}
	Ok(lu)
}

/// Factor `lu` in place sequentially and reject exact zero or nonfinite `U` pivots.
///
/// No arbitrary pivot-magnitude cutoff is applied: `faer`'s unblocked kernel
/// multiplies by `pivot.recip()`, so rank deficiency manifests as either an
/// exact zero diagonal entry or a propagated nonfinite (`Inf`/`NaN`) entry.
fn factor_in_place<'a>(
	lu: &mut Mat<Complex64>,
	forward: &'a mut [usize],
	backward: &'a mut [usize],
	scratch_req: StackReq,
	alloc_error: &'static str,
	singular_error: &'static str,
) -> Result<PermRef<'a, usize>, CfdError> {
	let n = lu.nrows();
	let mut scratch =
		MemBuffer::try_new(scratch_req).map_err(|_| CfdError::InvalidInput(alloc_error))?;
	let (_, perm) = lu_in_place(
		lu.as_mut(),
		forward,
		backward,
		Par::Seq,
		MemStack::new(&mut scratch),
		Spec::default(),
	);
	drop(scratch);
	for i in 0..n {
		let diag = *lu.get(i, i);
		if diag.norm() == 0.0 || !is_finite(diag) {
			return Err(CfdError::Assembly(singular_error));
		}
	}
	Ok(perm)
}

/// Solve `operator * x = rhs` using sequential `faer` partial-pivoting LU.
pub(super) fn solve(
	operator: &SparseMatrix,
	rhs: &[Complex64],
	plan: LuPlan,
) -> Result<Vec<Complex64>, CfdError> {
	let n = operator.rows();
	if rhs.len() != n || rhs.iter().any(|&z| !is_finite(z)) {
		return Err(CfdError::InvalidInput("classical history rhs input"));
	}
	let mut lu = load_operator(operator, "classical history allocation")?;
	let mut b = allocate_mat(n, 1, "classical history allocation")?;
	for (i, &value) in rhs.iter().enumerate() {
		*b.get_mut(i, 0) = value;
	}
	let mut forward = allocate_indices(n, "classical history allocation")?;
	let mut backward = allocate_indices(n, "classical history allocation")?;
	let perm = factor_in_place(
		&mut lu,
		&mut forward,
		&mut backward,
		plan.factor_scratch,
		"classical history allocation",
		"singular classical history",
	)?;
	let mut scratch = MemBuffer::try_new(plan.op_scratch)
		.map_err(|_| CfdError::InvalidInput("classical history allocation"))?;
	solve_in_place(
		lu.as_ref(),
		lu.as_ref(),
		perm,
		b.as_mut(),
		Par::Seq,
		MemStack::new(&mut scratch),
	);
	drop(scratch);
	drop(forward);
	drop(backward);
	drop(lu);
	let mut solution = Vec::new();
	solution
		.try_reserve_exact(n)
		.map_err(|_| CfdError::InvalidInput("classical history allocation"))?;
	for i in 0..n {
		let value = *b.get(i, 0);
		if !is_finite(value) {
			return Err(CfdError::Assembly("nonfinite classical history solution"));
		}
		solution.push(value);
	}
	Ok(solution)
}

/// Compute an approximate dense inverse in **row-major** order (`out[i * n + k]`).
///
/// The row-major layout matches `history_spectrum::check_inverse`.
pub(super) fn inverse(operator: &SparseMatrix, plan: LuPlan) -> Result<Vec<Complex64>, CfdError> {
	let n = operator.rows();
	let mut lu = load_operator(operator, "reference spectral allocation")?;
	let mut inv = allocate_mat(n, n, "reference spectral allocation")?;
	let mut forward = allocate_indices(n, "reference spectral allocation")?;
	let mut backward = allocate_indices(n, "reference spectral allocation")?;
	let perm = factor_in_place(
		&mut lu,
		&mut forward,
		&mut backward,
		plan.factor_scratch,
		"reference spectral allocation",
		"singular/nonfinite reference spectral pivot",
	)?;
	let mut scratch = MemBuffer::try_new(plan.op_scratch)
		.map_err(|_| CfdError::InvalidInput("reference spectral allocation"))?;
	faer_inverse(
		inv.as_mut(),
		lu.as_ref(),
		lu.as_ref(),
		perm,
		Par::Seq,
		MemStack::new(&mut scratch),
	);
	drop(scratch);
	drop(forward);
	drop(backward);
	drop(lu);
	let square = n.checked_mul(n).ok_or(CfdError::InvalidInput(
		"reference spectral dimension overflow",
	))?;
	let mut out = Vec::new();
	out.try_reserve_exact(square)
		.map_err(|_| CfdError::InvalidInput("reference spectral allocation"))?;
	for i in 0..n {
		for k in 0..n {
			let value = *inv.get(i, k);
			if !is_finite(value) {
				return Err(CfdError::Assembly("nonfinite reference inverse candidate"));
			}
			out.push(value);
		}
	}
	Ok(out)
}

#[cfg(test)]
#[allow(
	clippy::arithmetic_side_effects,
	clippy::indexing_slicing,
	clippy::panic_in_result_fn,
	reason = "Bounded unit tests verifying LU edge cases directly"
)]
mod tests {
	use super::*;
	use quest_numerics::{SparseFormat, SparseLimits};

	fn csr(n: usize, triplets: Vec<(usize, usize, Complex64)>) -> Result<SparseMatrix, CfdError> {
		Ok(SparseMatrix::from_triplets(
			n,
			n,
			SparseFormat::Csr,
			triplets,
			SparseLimits::default(),
		)?)
	}

	#[test]
	fn rejects_zero_row_zero_column_and_rank_deficient_matrices() -> Result<(), CfdError> {
		// Exact zero row (row 1 empty).
		let zero_row = csr(
			3,
			vec![(0, 0, Complex64::from(1.0)), (2, 2, Complex64::from(2.0))],
		)?;
		let rhs = vec![Complex64::from(1.0); 3];
		assert!(solve(&zero_row, &rhs, LuPlan::solve(3)?).is_err());
		assert!(inverse(&zero_row, LuPlan::inverse(3)?).is_err());

		// Exact zero column (col 1 empty).
		let zero_col = csr(
			3,
			vec![
				(0, 0, Complex64::from(1.0)),
				(1, 2, Complex64::from(1.0)),
				(2, 2, Complex64::from(2.0)),
			],
		)?;
		assert!(solve(&zero_col, &rhs, LuPlan::solve(3)?).is_err());
		assert!(inverse(&zero_col, LuPlan::inverse(3)?).is_err());

		// Rank-deficient matrix with all nonzero entries (triggers faer .recip() -> Inf/NaN).
		// Columns 0 and 1 are identical and every ratio in column 0 is exactly 1.0, so
		// elimination cancels column 1 to exact zero in binary64.
		for n in [3_usize, 20_usize] {
			let mut triplets = Vec::new();
			for i in 0..n {
				for j in 0..n {
					let value = if j < 2 {
						Complex64::new(1.0, 1.0)
					} else if i == j {
						Complex64::new(2.0, -1.0)
					} else {
						Complex64::new(0.5, 0.5)
					};
					triplets.push((i, j, value));
				}
			}
			let rank_def = csr(n, triplets)?;
			let rhs = vec![Complex64::from(1.0); n];
			let solve_err = solve(&rank_def, &rhs, LuPlan::solve(n)?).err();
			assert!(
				matches!(solve_err, Some(CfdError::Assembly(_))),
				"expected Assembly error for rank-deficient solve n={n}, got {solve_err:?}"
			);
			let inv_err = inverse(&rank_def, LuPlan::inverse(n)?).err();
			assert!(
				matches!(inv_err, Some(CfdError::Assembly(_))),
				"expected Assembly error for rank-deficient inverse n={n}, got {inv_err:?}"
			);
		}
		Ok(())
	}

	#[test]
	fn rejects_nonfinite_rhs_without_panicking() -> Result<(), CfdError> {
		let id = csr(
			2,
			vec![(0, 0, Complex64::from(1.0)), (1, 1, Complex64::from(1.0))],
		)?;
		for bad in [
			Complex64::new(f64::NAN, 0.0),
			Complex64::new(0.0, f64::INFINITY),
			Complex64::new(f64::NEG_INFINITY, 0.0),
		] {
			let err = solve(&id, &[bad, Complex64::from(1.0)], LuPlan::solve(2)?).err();
			assert!(matches!(err, Some(CfdError::InvalidInput(_))));
		}
		Ok(())
	}

	#[test]
	fn preserves_tiny_well_conditioned_pivots_without_magnitude_cutoff() -> Result<(), CfdError> {
		let tiny = Complex64::new(1e-150, -1e-150);
		let a = csr(2, vec![(0, 0, tiny), (1, 1, tiny)])?;
		let rhs = vec![
			tiny * Complex64::new(2.0, 1.0),
			tiny * Complex64::new(-3.0, 0.5),
		];
		let x = solve(&a, &rhs, LuPlan::solve(2)?)?;
		assert!((x[0] - Complex64::new(2.0, 1.0)).norm() < 1e-13);
		assert!((x[1] - Complex64::new(-3.0, 0.5)).norm() < 1e-13);
		let inv = inverse(&a, LuPlan::inverse(2)?)?;
		let expected = Complex64::from(1.0) / tiny;
		assert!((inv[0] - expected).norm() / expected.norm() < 1e-13);
		assert!((inv[3] - expected).norm() / expected.norm() < 1e-13);
		Ok(())
	}

	#[test]
	fn inverse_returns_row_major_layout_for_nonsymmetric_complex_matrix() -> Result<(), CfdError> {
		// Upper-triangular non-symmetric complex matrix; inverse is NOT symmetric.
		let a = csr(
			3,
			vec![
				(0, 0, Complex64::new(1.0, 0.0)),
				(0, 1, Complex64::new(2.0, -1.0)),
				(0, 2, Complex64::new(0.0, 3.0)),
				(1, 1, Complex64::new(1.0, 1.0)),
				(1, 2, Complex64::new(-1.0, 2.0)),
				(2, 2, Complex64::new(2.0, 0.0)),
			],
		)?;
		let inv = inverse(&a, LuPlan::inverse(3)?)?;
		assert_eq!(inv.len(), 9);
		// Strictly lower entry must be zero in row-major order; strictly upper nonzero.
		assert!(inv[3].norm() < 1e-14);
		assert!(inv[1].norm() > 0.5);
		// Verify X * A = I using row-major indexing x[i * n + k].
		for i in 0..3 {
			for j in 0..3 {
				let mut sum = Complex64::new(0.0, 0.0);
				for k in 0..3 {
					let a_kj = a
						.row(k)
						.find(|(col, _)| *col == j)
						.map_or(Complex64::new(0.0, 0.0), |(_, v)| v);
					sum += inv[i * 3 + k] * a_kj;
				}
				let target = if i == j {
					Complex64::from(1.0)
				} else {
					Complex64::from(0.0)
				};
				assert!((sum - target).norm() < 1e-13);
			}
		}
		Ok(())
	}

	#[test]
	fn plan_bytes_match_padded_temp_mat_perm_and_scratch() -> Result<(), CfdError> {
		let n = 18_usize;
		let solve_plan = LuPlan::solve(n)?;
		let matrix_bytes = layout_size(temp_mat_scratch::<Complex64>(n, n), "test")?;
		let rhs_bytes = layout_size(temp_mat_scratch::<Complex64>(n, 1), "test")?;
		let factor_s = layout_size(
			lu_in_place_scratch::<usize, Complex64>(n, n, Par::Seq, Spec::default()),
			"test",
		)?;
		let solve_s = layout_size(
			solve_in_place_scratch::<usize, Complex64>(n, 1, Par::Seq),
			"test",
		)?;
		assert_eq!(
			solve_plan.bytes(),
			matrix_bytes + rhs_bytes + 2 * n * size_of::<usize>() + factor_s.max(solve_s)
		);

		let inv_plan = LuPlan::inverse(n)?;
		let inv_s = layout_size(inverse_scratch::<usize, Complex64>(n, Par::Seq), "test")?;
		assert_eq!(
			inv_plan.bytes(),
			2 * matrix_bytes + 2 * n * size_of::<usize>() + factor_s.max(inv_s)
		);
		Ok(())
	}
}
