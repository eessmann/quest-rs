//! Owned identifiers, signed controls, built-in gates, bound gates, and gate actions.
use super::super::{Error, Result};
use crate::{
	GateKind,
	angle::{Angle, BoundAngleTarget, ParameterId},
	gates::{Adjoint, Decomposition},
};
use std::collections::BTreeMap;

macro_rules! owned_id {
	($name:ident) => {
		#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
		#[cfg_attr(feature = "serde", derive(serde::Serialize))]
		#[doc = concat!(
					"An identity allocated by its finite program. Its index is read-only.\n",
					"```compile_fail,E0616\n",
					"fn forge(mut id: quest_language::quantum::", stringify!($name), ") { id.index = 1; }\n",
					"```",
				)]
		#[cfg_attr(feature = "serde", doc = concat!(
					"\nSerialized data cannot create a live identity directly.\n",
					"```compile_fail,E0277\n",
					"fn forge(json: &str) { let _ = serde_json::from_str::<quest_language::quantum::",
					stringify!($name), ">(json); }\n",
					"```",
				))]
		pub struct $name {
			pub(in crate::quantum) owner: u64,
			pub(in crate::quantum) index: usize,
		}
		impl $name {
			#[must_use]
			pub const fn owner(self) -> u64 {
				self.owner
			}
			#[must_use]
			pub const fn index(self) -> usize {
				self.index
			}
		}
	};
}
owned_id!(QubitId);
owned_id!(BitId);
owned_id!(OccurrenceId);
owned_id!(GateDefinitionId);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum ControlState {
	Zero,
	One,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct Control {
	qubit: QubitId,
	state: ControlState,
}
impl Control {
	#[must_use]
	pub const fn new(qubit: QubitId, state: ControlState) -> Self {
		Self { qubit, state }
	}
	#[must_use]
	pub const fn qubit(self) -> QubitId {
		self.qubit
	}
	#[must_use]
	pub const fn state(self) -> ControlState {
		self.state
	}
}

// Identity, parameter order and construction are generated from the semantic
// registry. Formulas in gate_matrix and verifier oracles stay independent.
macro_rules! define_circuit_adapters {
    (fixed { $($fixed:ident => ($($fm:tt)*);)* }
     angle { $($angle:ident => ($($am:tt)*);)* }
     euler { $euler:ident => ($($em:tt)*); }) => {
        /// Built-in gates use the `OpenQASM` 3.1 phase convention.
        #[derive(Debug, Clone, PartialEq)]
        pub enum Gate {
            $($fixed,)*
            $($angle(Angle),)*
            $euler { theta: Angle, phi: Angle, lambda: Angle },
        }
        #[derive(Debug, Clone, PartialEq)]
        pub enum BoundGate {
            $($fixed,)*
            $($angle(f64),)*
            $euler { theta: f64, phi: f64, lambda: f64 },
        }
        define_circuit_adapters!(@methods Gate, Angle; $($fixed),*; $($angle),*; $euler);
        define_circuit_adapters!(@methods BoundGate, f64; $($fixed),*; $($angle),*; $euler);
        impl Gate {
            /// Lift bound radians without assigning symbolic identities.
            /// # Errors
            /// Rejects nonfinite bound angles.
            pub fn from_bound(gate: &BoundGate) -> Result<Self> {
                Self::from_parameter_fn(gate.kind(), |index| {
                    let value = gate.parameters().nth(index)
                        .ok_or(Error::Unsupported("gate parameter index"))?;
                    Ok(Angle::radians(value)?)
                })
            }
            /// Parameters in registry order without allocating storage.
            pub fn angles(&self) -> impl Iterator<Item = &Angle> + Clone {
                self.parameter_refs()
            }
        }
        impl BoundGate {
            /// Parameters in registry order without allocating storage.
            pub fn parameters(&self) -> impl Iterator<Item = f64> + Clone {
                self.parameter_refs().copied()
            }
        }
    };
    (@methods $name:ident, $parameter:ty; $($fixed:ident),*; $($angle:ident),*; $euler:ident) => {
        impl $name {
            /// Identity from the shared semantic registry.
            #[must_use]
            pub const fn kind(&self) -> GateKind {
                match self {
                    $(Self::$fixed => GateKind::$fixed,)*
                    $(Self::$angle(..) => GateKind::$angle,)*
                    Self::$euler { .. } => GateKind::$euler,
                }
            }
            fn parameter_refs(&self) -> impl Iterator<Item = &$parameter> + Clone {
                match self {
                    $(Self::$fixed => [None, None, None],)*
                    $(Self::$angle(value) => [Some(value), None, None],)*
                    Self::$euler { theta, phi, lambda } => [Some(theta), Some(phi), Some(lambda)],
                }.into_iter().flatten()
            }
            fn from_parameter_fn(
                kind: GateKind,
                mut parameter: impl FnMut(usize) -> Result<$parameter>,
            ) -> Result<Self> {
                Ok(match kind {
                    $(GateKind::$fixed => Self::$fixed,)*
                    $(GateKind::$angle => Self::$angle(parameter(0)?),)*
                    GateKind::$euler => Self::$euler {
                        theta: parameter(0)?, phi: parameter(1)?, lambda: parameter(2)?,
                    },
                    GateKind::GlobalPhase => return Err(Error::Unsupported("global phase requires scalar dispatch")),
                    _ => return Err(Error::Unsupported("registry control base")),
                })
            }
        }
    };
}
crate::gates::circuit_registry!(define_circuit_adapters);

impl Gate {
	/// # Errors
	/// Rejects invalid semantic candidates, incompatible interfaces, and configured resource limits.
	pub fn equivalent_checked(&self, other: &Self) -> Result<bool> {
		match (self, other) {
			(Self::Rx(a), Self::Rx(b))
			| (Self::Ry(a), Self::Ry(b))
			| (Self::Rz(a), Self::Rz(b))
			| (Self::Phase(a), Self::Phase(b)) => Ok(a.equivalent_checked(b)?),
			(
				Self::U {
					theta: at,
					phi: ap,
					lambda: al,
				},
				Self::U {
					theta: bt,
					phi: bp,
					lambda: bl,
				},
			) => Ok(at.equivalent_checked(bt)?
				&& ap.equivalent_checked(bp)?
				&& al.equivalent_checked(bl)?),
			_ => Ok(self == other),
		}
	}
	/// # Errors
	/// Rejects invalid semantic candidates, incompatible interfaces, and configured resource limits.
	pub fn substitute(&self, bindings: &BTreeMap<ParameterId, Angle>, owner: u64) -> Result<Self> {
		Ok(match self {
			Self::Rx(a) => Self::Rx(a.substitute(bindings, owner)?),
			Self::Ry(a) => Self::Ry(a.substitute(bindings, owner)?),
			Self::Rz(a) => Self::Rz(a.substitute(bindings, owner)?),
			Self::Phase(a) => Self::Phase(a.substitute(bindings, owner)?),
			Self::U { theta, phi, lambda } => Self::U {
				theta: theta.substitute(bindings, owner)?,
				phi: phi.substitute(bindings, owner)?,
				lambda: lambda.substitute(bindings, owner)?,
			},
			x => x.clone(),
		})
	}
	#[must_use]
	pub const fn arity(&self) -> usize {
		self.kind().definition().target_count
	}
	/// # Errors
	/// Rejects exhausted exact angle budgets during negation.
	pub fn adjoint(&self) -> Result<Self> {
		match self.kind().definition().adjoint {
			Adjoint::SelfInverse => Ok(self.clone()),
			Adjoint::Gate(kind) => Self::from_parameter_fn(kind, |_| {
				Err(Error::Unsupported("fixed adjoint parameter"))
			}),
			Adjoint::Parameters(transforms) => Self::from_parameter_fn(self.kind(), |index| {
				let transform = transforms
					.get(index)
					.ok_or(Error::Unsupported("adjoint parameter mapping"))?;
				let angle = self
					.angles()
					.nth(transform.input)
					.ok_or(Error::Unsupported("adjoint parameter index"))?;
				if transform.negate {
					angle.negated().map_err(Into::into)
				} else {
					Ok(angle.clone())
				}
			}),
		}
	}
	/// # Errors
	/// Rejects invalid semantic candidates, incompatible interfaces, and configured resource limits.
	pub fn bind(
		&self,
		bindings: &BTreeMap<ParameterId, f64>,
	) -> Result<(BoundGate, Vec<Option<BoundAngleTarget>>)> {
		let mut parameters = [0.0; 3];
		let mut targets = Vec::new();
		for (output, angle) in parameters.iter_mut().zip(self.angles()) {
			let (value, target) = angle.evaluate_target(bindings)?;
			*output = value;
			targets.push(Some(target));
		}
		let parameters = parameters
			.get(..self.kind().definition().parameter_count)
			.ok_or(Error::Unsupported("gate parameter capacity"))?;
		Ok((BoundGate::from_kind(self.kind(), parameters)?, targets))
	}
}

impl BoundGate {
	/// Adapt a registry gate after intrinsic controls have been separated into operands.
	/// Global phase is a scalar operation and must use the caller's scalar dispatch.
	/// # Errors
	/// Rejects missing/extra or nonfinite parameters and scalar global phase.
	pub fn from_kind(kind: GateKind, parameters: &[f64]) -> Result<Self> {
		match GateAction::from_kind(kind, parameters)? {
			GateAction::Gate(gate) => Ok(gate),
			GateAction::GlobalPhase(_) => {
				Err(Error::Unsupported("global phase requires scalar dispatch"))
			}
		}
	}
}

/// Numerical action on a gate request's targets, subject to all its signed controls.
/// A global phase has no targets and acts on the selected control subspace.
#[derive(Debug, Clone, PartialEq)]
pub enum GateAction {
	Gate(BoundGate),
	GlobalPhase(f64),
}
impl GateAction {
	pub(crate) fn from_kind(kind: GateKind, parameters: &[f64]) -> Result<Self> {
		let expected = kind.definition().parameter_count;
		if parameters.len() != expected {
			return Err(Error::ParameterArity {
				expected,
				actual: parameters.len(),
			});
		}
		if parameters.iter().any(|value| !value.is_finite()) {
			return Err(Error::NonFinite);
		}
		if let Decomposition::Controlled { base, .. } = kind.definition().decomposition {
			return Self::from_kind(base, parameters);
		}
		let parameter = |index| {
			parameters.get(index).copied().ok_or(Error::ParameterArity {
				expected,
				actual: parameters.len(),
			})
		};
		if kind == GateKind::GlobalPhase {
			return Ok(Self::GlobalPhase(parameter(0)?));
		}
		BoundGate::from_parameter_fn(kind, parameter).map(Self::Gate)
	}

	/// Take the numerical adjoint while retaining the same operands.
	#[must_use]
	pub const fn adjoint(&self) -> Self {
		match self {
			Self::Gate(gate) => Self::Gate(gate.adjoint()),
			Self::GlobalPhase(radians) => Self::GlobalPhase(-*radians),
		}
	}
}
