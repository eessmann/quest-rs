use super::{Assumption, Error, Missing, Result, Supplied, nonnegative};
use quest_numerics::Interval;

/// Required normalization, absolute error and mathematical contract are typed states.
/// ```compile_fail
/// quest_qsvt::analysis::BlockEncodingBound::builder().build();
/// ```
pub struct EncodingBoundBuilder<A = Missing, E = Missing, P = Missing> {
	alpha: A,
	error: E,
	premise: P,
	oracle: Option<(Interval, Assumption)>,
}
/// Conditional guarantee ||A - alpha L† U R|| <= epsilon with both A/alpha
/// and L†UR contractions.
///
/// The normalization is an enclosure of the exact
/// composed expression, never an implicitly exact rounded product.
#[derive(Debug, Clone)]
pub struct BlockEncodingBound {
	pub(super) alpha: Interval,
	pub(super) normalized_error: Interval,
	pub(super) oracle: Option<Interval>,
	assumptions: Vec<Assumption>,
}
impl BlockEncodingBound {
	#[must_use]
	pub const fn builder() -> EncodingBoundBuilder {
		EncodingBoundBuilder {
			alpha: Missing,
			error: Missing,
			premise: Missing,
			oracle: None,
		}
	}
	#[must_use]
	pub const fn normalization(&self) -> Interval {
		self.alpha
	}
	#[must_use]
	pub const fn normalized_error(&self) -> Interval {
		self.normalized_error
	}
	#[must_use]
	pub const fn full_oracle_error(&self) -> Option<Interval> {
		self.oracle
	}
	#[must_use]
	pub fn assumptions(&self) -> &[Assumption] {
		&self.assumptions
	}
	/// # Errors
	/// Rejects an unbounded interval result.
	pub fn absolute_error(&self) -> Result<Interval> {
		Ok(self.alpha.checked_mul(self.normalized_error)?)
	}
	/// Under both contraction premises, normalized product error is eL + eR.
	/// # Errors
	/// Rejects nonfinite composed arithmetic or provenance allocation failure.
	pub fn product(self, rhs: Self) -> Result<Self> {
		let alpha = self.alpha.checked_mul(rhs.alpha)?;
		let normalized_error = self.normalized_error.checked_add(rhs.normalized_error)?;
		let oracle = self
			.oracle
			.zip(rhs.oracle)
			.map(|(a, b)| a.checked_add(b))
			.transpose()?;
		let mut assumptions = self.assumptions;
		assumptions
			.try_reserve(rhs.assumptions.len())
			.map_err(|_| Error::Budget("assumption composition"))?;
		assumptions.extend(rhs.assumptions);
		Ok(Self {
			alpha,
			normalized_error,
			oracle,
			assumptions,
		})
	}
	/// The off-diagonal Hermitian lift preserves normalization and operator-norm error.
	#[must_use]
	pub const fn hermitianize(self) -> Self {
		self
	}
}
impl<E, P> EncodingBoundBuilder<Missing, E, P> {
	/// # Errors
	/// Requires a finite strictly positive normalization, interpreted exactly as supplied.
	pub fn normalization(
		self,
		alpha: f64,
	) -> Result<EncodingBoundBuilder<Supplied<Interval>, E, P>> {
		if !alpha.is_finite() || alpha <= 0.0 {
			return Err(Error::Input("positive finite normalization"));
		}
		Ok(EncodingBoundBuilder {
			alpha: Supplied(Interval::point(alpha)?),
			error: self.error,
			premise: self.premise,
			oracle: self.oracle,
		})
	}
}
impl<A, P> EncodingBoundBuilder<A, Missing, P> {
	/// # Errors
	/// Requires a finite nonnegative absolute projected-block error.
	pub fn absolute_error(
		self,
		error: f64,
	) -> Result<EncodingBoundBuilder<A, Supplied<Interval>, P>> {
		Ok(EncodingBoundBuilder {
			alpha: self.alpha,
			error: Supplied(nonnegative(error)?),
			premise: self.premise,
			oracle: self.oracle,
		})
	}
}
impl<A, E> EncodingBoundBuilder<A, E, Missing> {
	/// Assert the stated normalization/error semantics and contraction of both
	/// the exact normalized reference and the encoded block. No finite matrix
	/// residual establishes these mathematical assertions automatically.
	#[must_use]
	pub fn assume_contract(
		self,
		premise: Assumption,
	) -> EncodingBoundBuilder<A, E, Supplied<Assumption>> {
		EncodingBoundBuilder {
			alpha: self.alpha,
			error: self.error,
			premise: Supplied(premise),
			oracle: self.oracle,
		}
	}
}
impl<A, E, P> EncodingBoundBuilder<A, E, P> {
	/// Assert a separate full-unitary operator-norm error. This never follows
	/// merely from the projected-block error.
	/// # Errors
	/// Requires a finite nonnegative error.
	pub fn full_oracle_error(mut self, error: f64, premise: Assumption) -> Result<Self> {
		self.oracle = Some((nonnegative(error)?, premise));
		Ok(self)
	}
}
impl EncodingBoundBuilder<Supplied<Interval>, Supplied<Interval>, Supplied<Assumption>> {
	/// # Errors
	/// Rejects an unbounded normalized error.
	pub fn build(self) -> Result<BlockEncodingBound> {
		let normalized_error = self.error.0.checked_div(self.alpha.0)?;
		let mut assumptions = vec![self.premise.0];
		let oracle = self.oracle.map(|(bound, premise)| {
			assumptions.push(premise);
			bound
		});
		Ok(BlockEncodingBound {
			alpha: self.alpha.0,
			normalized_error,
			oracle,
			assumptions,
		})
	}
}
