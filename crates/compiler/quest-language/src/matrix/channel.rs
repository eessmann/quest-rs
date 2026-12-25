//! Kraus channel completeness verification under distinct-allocation accounting.
use super::{Error, MatrixPolicy, NumericalOperator, Result, allocate, policy::multiply_into};
use faer::Accum;
use num_complex::Complex64;

/// Count distinct Kraus allocations and one Gram matrix against the policy.
/// # Errors
/// Rejects invalid dimensions, nonfinite values, failed numerical admission, and allocation limits.
pub fn check_channel(
	kraus: &[NumericalOperator],
	tolerance: f64,
	policy: MatrixPolicy,
) -> Result<()> {
	let mut seen = std::collections::BTreeSet::new();
	let max_bytes = kraus
		.iter()
		.try_fold(policy.max_bytes, |remaining, matrix| {
			if seen.insert(matrix.storage()) {
				remaining
					.checked_sub(matrix.bytes())
					.ok_or(Error::Budget("matrix bytes"))
			} else {
				Ok(remaining)
			}
		})?;
	check_channel_gram(kraus, tolerance, MatrixPolicy { max_bytes })
}

#[expect(
	clippy::arithmetic_side_effects,
	reason = "Complex subtraction cannot panic; residual finiteness is checked"
)]
/// The caller has admitted the distinct inputs. Only Gram scratch remains.
pub fn check_channel_gram(
	kraus: &[NumericalOperator],
	tolerance: f64,
	policy: MatrixPolicy,
) -> Result<()> {
	if !tolerance.is_finite() || tolerance < 0.0 {
		return Err(Error::NonFinite);
	}
	let dim = kraus.first().ok_or(Error::MatrixShape)?.dimension();
	if kraus.iter().any(|x| x.dimension() != dim) {
		return Err(Error::MatrixDimension);
	}
	let mut sum = allocate(dim, policy, |_, _| Complex64::new(0.0, 0.0))?;
	for k in kraus {
		sum = multiply_into(sum, k.view().adjoint(), k.view(), Accum::Add);
	}
	for i in 0..dim {
		sum[(i, i)] -= Complex64::new(1.0, 0.0);
	}
	let residual = sum.norm_l2();
	if !residual.is_finite() {
		return Err(Error::NonFinite);
	}
	if residual > tolerance {
		return Err(Error::ChannelCompleteness {
			residual,
			tolerance,
		});
	}
	Ok(())
}
