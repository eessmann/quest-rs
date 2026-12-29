//! Exact affine angle expressions, source obligations, and opaque finite floating angles.
use super::{Error, ParameterId, Result};
use crate::rational::RBig;
use crate::symbolic::{Expr, Owner, Symbol};
use dashu_base::BitTest;
use dashu_int::IBig;
use std::{
	collections::BTreeMap,
	ops::Deref,
	sync::{Arc, OnceLock},
};

/// A finite floating angle remains opaque to exact rewrite rules.
#[derive(Debug, Clone, PartialEq)]
pub struct Angle(pub(super) AngleExpr);

#[derive(Debug)]
pub struct SymbolicAngle {
	pub(super) expr: Expr,
	pub(super) finite_constant: OnceLock<f64>,
}
impl SymbolicAngle {
	pub(super) fn new(expr: Expr) -> Arc<Self> {
		Arc::new(Self {
			expr,
			finite_constant: OnceLock::new(),
		})
	}
}
impl Deref for SymbolicAngle {
	type Target = Expr;
	fn deref(&self) -> &Self::Target {
		&self.expr
	}
}
impl PartialEq for SymbolicAngle {
	fn eq(&self, other: &Self) -> bool {
		self.expr == other.expr
	}
}

#[derive(Debug, Clone, PartialEq)]
pub enum AngleExpr {
	Symbolic(Arc<SymbolicAngle>),
	Opaque(f64),
	Negative(Arc<Self>),
}

/// Exact target identity retained beside a numerical bound gate parameter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BoundAngleTarget {
	DyadicRadians {
		bits: u64,
	},
	RationalPi {
		numerator: IBig,
		denominator: IBig,
	},
	AffinePi {
		radians_numerator: IBig,
		radians_denominator: IBig,
		pi_numerator: IBig,
		pi_denominator: IBig,
	},
}

impl Angle {
	pub(crate) const fn expression(&self) -> &AngleExpr {
		&self.0
	}
	// Retained calls preserve the source tree, including the sign of
	// an opaque zero under negation, across binding and optimizer replay.
	pub(crate) fn same_source(&self, other: &Self) -> bool {
		fn same(a: &AngleExpr, b: &AngleExpr) -> bool {
			match (a, b) {
				(AngleExpr::Opaque(x), AngleExpr::Opaque(y)) => x.to_bits() == y.to_bits(),
				(AngleExpr::Negative(x), AngleExpr::Negative(y)) => same(x, y),
				_ => a == b,
			}
		}
		same(&self.0, &other.0)
	}

	/// Independently replay a parameter-free exact source before inspecting its coefficients.
	#[must_use]
	pub fn independent_constant_summary(&self) -> Option<(&RBig, &RBig)> {
		if let AngleExpr::Symbolic(expr) = &self.0 {
			expr.independent_constant_summary()
		} else {
			None
		}
	}

	/// # Errors
	/// Rejects foreign or missing parameters, nonfinite arithmetic, and exhausted exact-arithmetic budgets.
	pub fn binding_work_estimate(&self) -> Result<u64> {
		match &self.0 {
			AngleExpr::Symbolic(value) => value.binding_work_estimate().map_err(Error::from),
			AngleExpr::Opaque(_) => Ok(1),
			AngleExpr::Negative(inner) => Self((**inner).clone())
				.binding_work_estimate()?
				.checked_add(1)
				.ok_or(Error::Budget("angle binding work")),
		}
	}
	/// # Errors
	/// Rejects foreign or missing parameters, nonfinite arithmetic, and exhausted exact-arithmetic budgets.
	pub fn retained_bytes(&self) -> Result<usize> {
		match &self.0 {
			AngleExpr::Symbolic(value) => value
				.retained_bytes()
				.map_err(Error::from)?
				.checked_add(
					const {
						std::mem::size_of::<SymbolicAngle>() - std::mem::size_of::<Expr>()
							+ 3 * std::mem::size_of::<usize>()
					},
				)
				.ok_or(Error::Budget("symbolic angle storage")),
			AngleExpr::Opaque(_) => Ok(0),
			AngleExpr::Negative(inner) => Self((**inner).clone())
				.retained_bytes()?
				.checked_add(
					const { std::mem::size_of::<AngleExpr>() + 2 * std::mem::size_of::<usize>() },
				)
				.ok_or(Error::Budget("angle storage")),
		}
	}
	/// # Errors
	/// Rejects foreign or missing parameters, nonfinite arithmetic, and exhausted exact-arithmetic budgets.
	pub fn equivalent_checked(&self, other: &Self) -> Result<bool> {
		match (&self.0, &other.0) {
			(AngleExpr::Symbolic(a), AngleExpr::Symbolic(b)) => Ok(a.equivalent_checked(b)?),
			_ => Ok(self == other),
		}
	}
	/// # Errors
	/// Rejects foreign or missing parameters, nonfinite arithmetic, and exhausted exact-arithmetic budgets.
	pub fn equivalence_work_estimate(&self) -> Result<u64> {
		match &self.0 {
			AngleExpr::Symbolic(value) => u64::try_from(value.source_node_count())
				.map_err(|_| Error::Budget("angle equivalence work")),
			AngleExpr::Opaque(_) => Ok(1),
			AngleExpr::Negative(inner) => Self((**inner).clone())
				.equivalence_work_estimate()?
				.checked_add(1)
				.ok_or(Error::Budget("angle equivalence work")),
		}
	}
	/// # Errors
	/// Rejects foreign or missing parameters, nonfinite arithmetic, and exhausted exact-arithmetic budgets.
	pub fn substitute(&self, bindings: &BTreeMap<ParameterId, Self>, owner: u64) -> Result<Self> {
		match &self.0 {
			AngleExpr::Symbolic(value) => {
				let mut replacements = Vec::new();
				for symbol in value.parameters() {
					let id = ParameterId {
						owner: symbol.owner().id(),
						index: usize::try_from(symbol.index()).map_err(|_| Error::InvalidId)?,
					};
					replacements.push((symbol, bindings.get(&id).ok_or(Error::Binding)?));
				}
				if replacements.is_empty() {
					return Ok(self.clone());
				}
				if replacements.iter().any(|(_, angle)| !angle.is_exact()) {
					if let Some((symbol, negative)) = value.signed_parameter_leaf() {
						let id = ParameterId {
							owner: symbol.owner().id(),
							index: usize::try_from(symbol.index()).map_err(|_| Error::InvalidId)?,
						};
						let argument = bindings.get(&id).ok_or(Error::Binding)?;
						return if negative {
							argument.negated()
						} else {
							Ok(argument.clone())
						};
					}
					return Err(Error::Unsupported("opaque compound angle substitution"));
				}
				let exact = replacements
					.into_iter()
					.map(|(symbol, angle)| match &angle.0 {
						AngleExpr::Symbolic(value) => Ok((symbol, value.expr.clone())),
						_ => Err(Error::Unsupported("opaque compound angle substitution")),
					})
					.collect::<Result<Vec<_>>>()?;
				Ok(Self(AngleExpr::Symbolic(SymbolicAngle::new(
					value.substitute_into(Owner::new(owner), &exact)?,
				))))
			}
			AngleExpr::Negative(inner) => Self((**inner).clone())
				.substitute(bindings, owner)?
				.negated(),
			AngleExpr::Opaque(_) => Ok(self.clone()),
		}
	}
	/// # Errors
	/// Rejects a zero denominator.
	pub fn pi(numerator: i64, denominator: i64) -> Result<Self> {
		if denominator == 0 {
			return Err(Error::ZeroDenominator);
		}
		Ok(Self(AngleExpr::Symbolic(SymbolicAngle::new(Expr::pi(
			RBig::from_parts_signed(numerator.into(), denominator.into()),
		)?))))
	}
	/// Admit an arbitrary rational multiple of pi. Native Dashu values are
	/// already reduced with a positive denominator. Conversion to finite
	/// machine radians remains a fallible step during binding.
	/// # Errors
	/// Rejects exhausted exact coefficient budgets.
	pub fn rational_pi(value: RBig) -> Result<Self> {
		if u64::try_from(value.numerator().bit_len())
			.unwrap_or(u64::MAX)
			.max(u64::try_from(value.denominator().bit_len()).unwrap_or(u64::MAX))
			> 16_384
		{
			return Err(Error::Budget("exact angle coefficient bits"));
		}
		Ok(Self(AngleExpr::Symbolic(SymbolicAngle::new(Expr::pi(
			value,
		)?))))
	}
	/// Admit an exact `r + s*pi` angle.
	/// # Errors
	/// Rejects exhausted exact-expression budgets.
	pub fn affine(radians: RBig, pi: RBig) -> Result<Self> {
		if [
			u64::try_from(radians.numerator().bit_len()).unwrap_or(u64::MAX),
			u64::try_from(radians.denominator().bit_len()).unwrap_or(u64::MAX),
			u64::try_from(pi.numerator().bit_len()).unwrap_or(u64::MAX),
			u64::try_from(pi.denominator().bit_len()).unwrap_or(u64::MAX),
		]
		.into_iter()
		.any(|bits| bits > 16_384)
		{
			return Err(Error::Budget("exact angle coefficient bits"));
		}
		Ok(Self(AngleExpr::Symbolic(SymbolicAngle::new(Expr::affine(
			radians, pi,
		)?))))
	}
	/// # Errors
	/// Rejects nonfinite angle values.
	pub const fn radians(value: f64) -> Result<Self> {
		if !value.is_finite() {
			return Err(Error::NonFinite);
		}
		Ok(Self(AngleExpr::Opaque(value)))
	}
	/// # Errors
	/// Rejects an unrepresentable parameter index or exhausted exact budgets.
	pub fn parameter(id: ParameterId) -> Result<Self> {
		let index = u64::try_from(id.index).map_err(|_| Error::InvalidId)?;
		Ok(Self(AngleExpr::Symbolic(SymbolicAngle::new(
			Expr::parameter(Symbol::new(Owner::new(id.owner), index))?,
		))))
	}
	/// # Errors
	/// Rejects exhausted exact-expression budgets.
	pub fn negated(&self) -> Result<Self> {
		match &self.0 {
			AngleExpr::Symbolic(value) => {
				let result = SymbolicAngle::new(value.neg()?);
				if let Some(finite) = value.finite_constant.get() {
					let _ = result.finite_constant.set(-finite);
				}
				Ok(Self(AngleExpr::Symbolic(result)))
			}
			AngleExpr::Negative(x) => Ok(Self((**x).clone())),
			x @ AngleExpr::Opaque(_) => Ok(Self(AngleExpr::Negative(Arc::new(x.clone())))),
		}
	}
	/// Checked exact addition. Opaque radians do not gain algebraic privileges.
	/// # Errors
	/// Rejects opaque operands, foreign owners, or exhausted exact budgets.
	pub fn added(&self, other: &Self) -> Result<Self> {
		match (&self.0, &other.0) {
			(AngleExpr::Symbolic(a), AngleExpr::Symbolic(b)) => {
				Ok(Self(AngleExpr::Symbolic(SymbolicAngle::new(a.add(b)?))))
			}
			_ => Err(Error::Unsupported("opaque angle addition")),
		}
	}
	/// Checked exact rational scaling.
	/// # Errors
	/// Rejects opaque operands, zero denominators, or exhausted budgets.
	pub fn scaled_ratio(&self, numerator: IBig, denominator: IBig) -> Result<Self> {
		match &self.0 {
			AngleExpr::Symbolic(value) => Ok(Self(AngleExpr::Symbolic(SymbolicAngle::new(
				value.scale_ratio(numerator, denominator)?,
			)))),
			_ => Err(Error::Unsupported("opaque angle scaling")),
		}
	}
	#[must_use]
	pub const fn is_exact(&self) -> bool {
		matches!(&self.0, AngleExpr::Symbolic(_))
	}
	#[must_use]
	pub fn rational_pi_identity(&self) -> Option<RBig> {
		if let AngleExpr::Symbolic(value) = &self.0 {
			value.pi_identity()
		} else {
			None
		}
	}
	pub(crate) fn is_signed_parameter(&self) -> bool {
		matches!(&self.0, AngleExpr::Symbolic(value) if value.signed_parameter_leaf().is_some())
	}
	#[must_use]
	pub fn safe_inverse(&self) -> bool {
		match &self.0 {
			AngleExpr::Symbolic(value) if value.signed_parameter_leaf().is_some() => true,
			AngleExpr::Symbolic(value) if !value.has_source_parameters() => {
				self.evaluate(&BTreeMap::new()).is_ok()
			}
			_ => false,
		}
	}
	#[must_use]
	pub fn plus_exact(&self, other: &Self) -> Option<Self> {
		let (AngleExpr::Symbolic(a), AngleExpr::Symbolic(b)) = (&self.0, &other.0) else {
			return None;
		};
		if a.has_source_parameters() || b.has_source_parameters() {
			return None;
		}
		self.evaluate(&BTreeMap::new()).ok()?;
		other.evaluate(&BTreeMap::new()).ok()?;
		let sum = self.added(other).ok()?;
		if let AngleExpr::Symbolic(value) = &sum.0 {
			let finite =
				crate::rational::to_affine_f64(value.constant(), value.pi_coefficient()).ok()?;
			let _ = value.finite_constant.set(finite);
		}
		Some(sum)
	}
	#[must_use]
	pub fn is_zero(&self) -> bool {
		matches!(&self.0, AngleExpr::Symbolic(value)
            if value.is_zero()
                && !value.has_source_parameters()
                && self.evaluate(&BTreeMap::new()).is_ok())
	}
	/// # Errors
	/// Rejects invalid parameter indices.
	pub fn parameters(&self) -> Result<Vec<ParameterId>> {
		match &self.0 {
			AngleExpr::Symbolic(value) => value
				.parameters()
				.map(|symbol| {
					Ok(ParameterId {
						owner: symbol.owner().id(),
						index: usize::try_from(symbol.index()).map_err(|_| Error::InvalidId)?,
					})
				})
				.collect(),
			AngleExpr::Negative(inner) => Self((**inner).clone()).parameters(),
			AngleExpr::Opaque(_) => Ok(Vec::new()),
		}
	}
}
