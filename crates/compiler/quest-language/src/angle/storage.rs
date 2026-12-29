//! Rebuild closed execution values only after checking all original leaves.
use super::{Angle, AngleExpr, Error, Result, SymbolicAngle};
use crate::symbolic::Expr;
use std::collections::BTreeMap;
impl SymbolicAngle {
	/// Exact coefficients determine every execution bit except the sign
	/// that negating a previously resolved exact zero can preserve. Cold
	/// evaluation of exact zero gives +0. Underflow is not exact zero.
	pub(crate) fn negative_exact_zero(&self) -> bool {
		self.is_zero()
			&& self
				.finite_constant
				.get()
				.is_some_and(|x| x.is_sign_negative())
	}
}

impl Angle {
	pub(crate) fn restored_parameterized(expr: Expr, owner: u64) -> Result<Self> {
		if !expr.has_source_parameters() {
			return Err(Error::Binding);
		}
		expr.validate_owner(crate::symbolic::Owner::new(owner))?;
		expr.verify()?;
		Ok(Self(AngleExpr::Symbolic(SymbolicAngle::new(expr))))
	}
	pub(crate) fn restored_constant(expr: Expr, bits: u64) -> Result<Self> {
		if expr.has_source_parameters() {
			return Err(Error::Binding);
		}
		expr.verify()?;
		let cold = Self(AngleExpr::Symbolic(SymbolicAngle::new(expr.clone())));
		let checked = cold.evaluate(&BTreeMap::new())?;
		if checked.to_bits() == bits {
			return Ok(cold);
		}
		// An adjoint may have negated a previously evaluated exact zero.
		// Underflow is not exact zero and must preserve its sign.
		if !expr.is_zero() || f64::from_bits(bits) != 0.0 {
			return Err(Error::Binding);
		}
		let value = SymbolicAngle::new(expr);
		value
			.finite_constant
			.set(-checked)
			.map_err(|_| Error::Binding)?;
		Ok(Self(AngleExpr::Symbolic(value)))
	}
}
