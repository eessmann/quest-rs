//! Kraus channel completeness verification under distinct-allocation accounting.
use super::{Error, MatrixPolicy, NumericalOperator, Result, allocate, policy::multiply_into};
use faer::Accum;
use num_complex::Complex64;
use std::sync::Arc;

/// A nonempty collection of finite operators of one dimension, checked for
/// completeness at the supplied tolerance. Clones share one immutable entry.
///
/// ```compile_fail
/// use quest_language::{KrausChannel, NumericalOperator};
/// fn replace(channel: &mut KrausChannel, matrix: NumericalOperator) {
///     channel.operators().fill(matrix);
/// }
/// ```
#[derive(Debug, Clone)]
pub struct KrausChannel {
	operators: Arc<[NumericalOperator]>,
	tolerance: f64,
	dimension: usize,
	num_qubits: usize,
}

impl KrausChannel {
	/// Check ‖Σ K†K − I‖ in the Frobenius norm. Each occurrence contributes to
	/// the sum. Each distinct matrix allocation and one Gram buffer must fit.
	///
	/// # Errors
	/// Rejects empty or mixed dimensions, invalid tolerance, nonfinite or
	/// excessive residuals and insufficient matrix storage.
	pub fn new(
		operators: Vec<NumericalOperator>,
		tolerance: f64,
		policy: MatrixPolicy,
	) -> Result<Self> {
		let mut seen = std::collections::BTreeSet::new();
		let max_bytes = operators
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
		drop(seen);
		Self::from_admitted_inputs(operators, tolerance, MatrixPolicy { max_bytes })
	}

	pub(crate) fn shares_storage_with(&self, other: &Self) -> bool {
		Arc::ptr_eq(&self.operators, &other.operators)
	}

	pub(crate) fn operator_storage(&self) -> Arc<[NumericalOperator]> {
		Arc::clone(&self.operators)
	}

	#[must_use]
	pub fn operators(&self) -> &[NumericalOperator] {
		&self.operators
	}

	/// The original admission tolerance, including the sign of zero.
	#[must_use]
	pub const fn tolerance(&self) -> f64 {
		self.tolerance
	}

	#[must_use]
	pub const fn dimension(&self) -> usize {
		self.dimension
	}

	#[must_use]
	pub const fn num_qubits(&self) -> usize {
		self.num_qubits
	}

	#[expect(
		clippy::arithmetic_side_effects,
		reason = "Complex subtraction cannot panic; residual finiteness is checked"
	)]
	/// The caller has admitted the distinct inputs. Only Gram scratch remains.
	pub(crate) fn from_admitted_inputs(
		operators: Vec<NumericalOperator>,
		tolerance: f64,
		policy: MatrixPolicy,
	) -> Result<Self> {
		if !tolerance.is_finite() || tolerance < 0.0 {
			return Err(Error::NonFinite);
		}
		let first = operators.first().ok_or(Error::MatrixShape)?;
		let dim = first.dimension();
		if operators.iter().any(|x| x.dimension() != dim) {
			return Err(Error::MatrixDimension);
		}
		let mut sum = allocate(dim, policy, |_, _| Complex64::new(0.0, 0.0))?;
		for k in &operators {
			sum = multiply_into(sum, k.view().adjoint(), k.view(), Accum::Add);
		}
		for i in 0..dim {
			sum[(i, i)] -= Complex64::new(1.0, 0.0);
		}
		let residual = sum.norm_l2();
		drop(sum);
		if !residual.is_finite() {
			return Err(Error::NonFinite);
		}
		if residual > tolerance {
			return Err(Error::ChannelCompleteness {
				residual,
				tolerance,
			});
		}
		Ok(Self {
			dimension: dim,
			num_qubits: first.num_qubits(),
			operators: operators.into(),
			tolerance,
		})
	}
}
