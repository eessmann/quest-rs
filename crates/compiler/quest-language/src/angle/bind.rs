//! Binding exact and opaque angles to finite binary64 radians with target provenance.
use super::{Angle, AngleExpr, BoundAngleTarget, Error, ParameterId, Result, SymbolicAngle};
use crate::symbolic::Expr;
use std::collections::BTreeMap;

impl Angle {
	/// # Errors
	/// Rejects foreign or missing parameters, nonfinite arithmetic, and exhausted exact-arithmetic budgets.
	pub fn evaluate(&self, bindings: &BTreeMap<ParameterId, f64>) -> Result<f64> {
		self.evaluate_target(bindings).map(|(value, _)| value)
	}
	/// # Errors
	/// Rejects foreign or missing parameters, nonfinite arithmetic, and exhausted exact-arithmetic budgets.
	pub fn evaluate_target(
		&self,
		bindings: &BTreeMap<ParameterId, f64>,
	) -> Result<(f64, BoundAngleTarget)> {
		match &self.0 {
			AngleExpr::Opaque(value) => Ok((
				*value,
				BoundAngleTarget::DyadicRadians {
					bits: value.to_bits(),
				},
			)),
			AngleExpr::Negative(inner) => {
				let (value, target) = Self((**inner).clone()).evaluate_target(bindings)?;
				let value = -value;
				let target = match target {
					BoundAngleTarget::DyadicRadians { .. } => BoundAngleTarget::DyadicRadians {
						bits: value.to_bits(),
					},
					BoundAngleTarget::RationalPi {
						numerator,
						denominator,
					} => BoundAngleTarget::RationalPi {
						numerator: std::ops::Neg::neg(numerator),
						denominator,
					},
					BoundAngleTarget::AffinePi {
						radians_numerator,
						radians_denominator,
						pi_numerator,
						pi_denominator,
					} => BoundAngleTarget::AffinePi {
						radians_numerator: std::ops::Neg::neg(radians_numerator),
						radians_denominator,
						pi_numerator: std::ops::Neg::neg(pi_numerator),
						pi_denominator,
					},
				};
				Ok((value, target))
			}
			AngleExpr::Symbolic(expr) => evaluate_symbolic_target(expr, bindings),
		}
	}
}
fn evaluate_symbolic_target(
	expr: &SymbolicAngle,
	bindings: &BTreeMap<ParameterId, f64>,
) -> Result<(f64, BoundAngleTarget)> {
	if let Some(finite) = expr.finite_constant.get() {
		return Ok((*finite, exact_target_from_expr(expr)));
	}
	if let Some((symbol, negative)) = expr.signed_parameter_leaf() {
		let id = ParameterId {
			owner: symbol.owner().id(),
			index: usize::try_from(symbol.index()).map_err(|_| Error::InvalidId)?,
		};
		let value = *bindings.get(&id).ok_or(Error::Binding)?;
		let value = if negative { -value } else { value };
		return Ok((
			value,
			BoundAngleTarget::DyadicRadians {
				bits: value.to_bits(),
			},
		));
	}
	if let Some(pi) = expr.pi_identity() {
		let value = crate::rational::to_pi_f64(&pi).map_err(map_pi_conversion)?;
		let _ = expr.finite_constant.set(value);
		return Ok((
			value,
			BoundAngleTarget::RationalPi {
				numerator: pi.numerator().clone(),
				denominator: pi.denominator().clone().into(),
			},
		));
	}
	let parameters: Vec<_> = expr.parameters().collect();
	let mut exact_bindings = Vec::new();
	exact_bindings
		.try_reserve_exact(parameters.len())
		.map_err(|_| Error::Budget("angle bindings"))?;
	for symbol in parameters {
		let id = ParameterId {
			owner: symbol.owner().id(),
			index: usize::try_from(symbol.index()).map_err(|_| Error::InvalidId)?,
		};
		let value = bindings.get(&id).ok_or(Error::Binding)?;
		exact_bindings.push((
			symbol,
			crate::rational::dyadic_from_bits(value.to_bits()).ok_or(Error::NonFinite)?,
		));
	}
	let (radians, pi) = expr.bind_checked(&exact_bindings, |radians, pi| {
		crate::rational::to_affine_f64(radians, pi)
			.map(|_| ())
			.map_err(map_pi_conversion)
	})?;
	let value = crate::rational::to_affine_f64(&radians, &pi).map_err(map_pi_conversion)?;
	if exact_bindings.is_empty() {
		let _ = expr.finite_constant.set(value);
	}
	Ok((
		value,
		BoundAngleTarget::AffinePi {
			radians_numerator: radians.numerator().clone(),
			radians_denominator: radians.denominator().clone().into(),
			pi_numerator: pi.numerator().clone(),
			pi_denominator: pi.denominator().clone().into(),
		},
	))
}
fn exact_target_from_expr(expr: &Expr) -> BoundAngleTarget {
	expr.pi_identity().map_or_else(
		|| BoundAngleTarget::AffinePi {
			radians_numerator: expr.constant().numerator().clone(),
			radians_denominator: expr.constant().denominator().clone().into(),
			pi_numerator: expr.pi_coefficient().numerator().clone(),
			pi_denominator: expr.pi_coefficient().denominator().clone().into(),
		},
		|pi| BoundAngleTarget::RationalPi {
			numerator: pi.numerator().clone(),
			denominator: pi.denominator().clone().into(),
		},
	)
}
const fn map_pi_conversion(error: crate::rational::PiConversionError) -> Error {
	match error {
		crate::rational::PiConversionError::NonFinite => Error::NonFinite,
		crate::rational::PiConversionError::Precision => Error::Budget("rational pi precision"),
	}
}
