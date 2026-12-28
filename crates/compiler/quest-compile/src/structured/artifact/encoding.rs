//! Canonical JSON encodings for angles, matrices, payloads, and oracle bodies.
use super::{ArtifactError, ArtifactLimits, Result, invalid};
use crate::{
	Angle, BoundAngleTarget, BoundGate, Control, ControlState, Gate, KrausChannel, MatrixPolicy,
	NumericalOperator, Operation, OracleFragment, QuantumPayload, QuantumRegionBuilder,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum AngleData {
	/// Exact multiple of pi, distinct from an affine source with zero radians.
	RationalPi {
		numerator: String,
		denominator: String,
	},
	Opaque {
		bits: u64,
	},
	Affine {
		radians_numerator: String,
		radians_denominator: String,
		pi_numerator: String,
		pi_denominator: String,
	},
}
impl AngleData {
	// The original publication still stores an affine pair for every exact value.
	pub(super) fn affine_target(target: &BoundAngleTarget) -> Self {
		if let BoundAngleTarget::RationalPi {
			numerator,
			denominator,
		} = target
		{
			Self::Affine {
				radians_numerator: "0".into(),
				radians_denominator: "1".into(),
				pi_numerator: numerator.to_string(),
				pi_denominator: denominator.to_string(),
			}
		} else {
			Self::target(target)
		}
	}

	pub(super) fn target(target: &BoundAngleTarget) -> Self {
		match target {
			BoundAngleTarget::DyadicRadians { bits } => Self::Opaque { bits: *bits },
			BoundAngleTarget::RationalPi {
				numerator,
				denominator,
			} => Self::RationalPi {
				numerator: numerator.to_string(),
				denominator: denominator.to_string(),
			},
			BoundAngleTarget::AffinePi {
				radians_numerator,
				radians_denominator,
				pi_numerator,
				pi_denominator,
			} => Self::Affine {
				radians_numerator: radians_numerator.to_string(),
				radians_denominator: radians_denominator.to_string(),
				pi_numerator: pi_numerator.to_string(),
				pi_denominator: pi_denominator.to_string(),
			},
		}
	}
	pub(super) fn angle(&self) -> Result<Angle> {
		fn ratio(n: &str, d: &str) -> Result<crate::RBig> {
			if n.len() > 5000 || d.len() > 5000 {
				return Err(ArtifactError::Budget);
			}
			quest_math::encoding::parse_rational(n, d).map_err(invalid)
		}
		Ok(match self {
			Self::RationalPi {
				numerator,
				denominator,
			} => Angle::rational_pi(ratio(numerator, denominator)?).map_err(invalid)?,
			Self::Opaque { bits } => Angle::radians(f64::from_bits(*bits)).map_err(invalid)?,
			Self::Affine {
				radians_numerator,
				radians_denominator,
				pi_numerator,
				pi_denominator,
			} => Angle::affine(
				ratio(radians_numerator, radians_denominator)?,
				ratio(pi_numerator, pi_denominator)?,
			)
			.map_err(invalid)?,
		})
	}
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct MatrixData {
	pub(super) dimension: usize,
	pub(super) entries: Vec<(u64, u64)>,
}
impl MatrixData {
	pub(super) fn encode(matrix: &NumericalOperator) -> Self {
		Self {
			dimension: matrix.dimension(),
			entries: (0..matrix.dimension())
				.flat_map(|row| {
					(0..matrix.dimension()).map(move |col| {
						let value = matrix.view()[(row, col)];
						(value.re.to_bits(), value.im.to_bits())
					})
				})
				.collect(),
		}
	}
	#[expect(
		clippy::indexing_slicing,
		clippy::arithmetic_side_effects,
		reason = "Matrix dimensions and complete entry count are checked before the allocation closure"
	)]
	pub(super) fn decode(self, limits: ArtifactLimits) -> Result<NumericalOperator> {
		let count = self
			.dimension
			.checked_mul(self.dimension)
			.ok_or(ArtifactError::Budget)?;
		if self.entries.len() != count || !self.dimension.is_power_of_two() {
			return Err(invalid("matrix shape"));
		}
		let policy = MatrixPolicy {
			max_bytes: limits.matrix_bytes,
		};
		policy.check(self.dimension, 1).map_err(invalid)?;
		if self
			.entries
			.iter()
			.any(|(re, im)| !f64::from_bits(*re).is_finite() || !f64::from_bits(*im).is_finite())
		{
			return Err(invalid("nonfinite matrix"));
		}
		NumericalOperator::from_fn(self.dimension, policy, |r, c| {
			let (re, im) = self.entries[r * self.dimension + c];
			num_complex::Complex64::new(f64::from_bits(re), f64::from_bits(im))
		})
		.map_err(invalid)
	}
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) enum PayloadData {
	Matrix {
		matrix: MatrixData,
		controls: Vec<bool>,
	},
	Channel {
		kraus: Vec<MatrixData>,
		tolerance: u64,
	},
}
impl PayloadData {
	pub(super) fn encode(payload: &QuantumPayload) -> Self {
		match payload {
			QuantumPayload::Matrix {
				matrix,
				control_states,
			} => Self::Matrix {
				matrix: MatrixData::encode(matrix),
				controls: control_states.to_vec(),
			},
			QuantumPayload::Channel(channel) => Self::Channel {
				kraus: channel.operators().iter().map(MatrixData::encode).collect(),
				tolerance: channel.tolerance().to_bits(),
			},
		}
	}
	pub(super) fn decode(self, limits: ArtifactLimits) -> Result<QuantumPayload> {
		Ok(match self {
			Self::Matrix { matrix, controls } => QuantumPayload::Matrix {
				matrix: matrix.decode(limits)?,
				control_states: controls.into(),
			},
			Self::Channel { kraus, tolerance } => {
				let kraus = kraus
					.into_iter()
					.map(|m| m.decode(limits))
					.collect::<Result<Vec<_>>>()?;
				QuantumPayload::Channel(
					KrausChannel::new(
						kraus,
						f64::from_bits(tolerance),
						MatrixPolicy {
							max_bytes: limits.matrix_bytes,
						},
					)
					.map_err(crate::Error::from)?,
				)
			}
		})
	}
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct OracleData {
	pub(super) qubits: usize,
	pub(super) tolerance: u64,
	pub(super) adjoint: bool,
	pub(super) operations: Vec<OracleOperation>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) enum OracleOperation {
	Gate {
		kind: quest_language::GateKind,
		parameters: Vec<u64>,
		targets: Vec<usize>,
		controls: Vec<(usize, bool)>,
	},
	Phase {
		radians: u64,
		controls: Vec<(usize, bool)>,
	},
	Matrix {
		matrix: MatrixData,
		targets: Vec<usize>,
		controls: Vec<(usize, bool)>,
	},
	Oracle {
		body: Box<OracleData>,
		targets: Vec<usize>,
		controls: Vec<(usize, bool)>,
	},
	Barrier {
		qubits: Vec<usize>,
	},
}
fn controls(values: &[Control]) -> Vec<(usize, bool)> {
	values
		.iter()
		.map(|c| (c.qubit().index(), c.state() == ControlState::One))
		.collect()
}
impl OracleData {
	pub(super) fn encode(fragment: &OracleFragment) -> Result<Self> {
		let mut operations = Vec::new();
		for operation in fragment.operations() {
			operations.push(match operation {
				Operation::Gate {
					gate,
					targets,
					controls: c,
				} => OracleOperation::Gate {
					kind: gate.kind(),
					parameters: gate.parameters().map(f64::to_bits).collect(),
					targets: targets.iter().map(|q| q.index()).collect(),
					controls: controls(c),
				},
				Operation::GlobalPhase {
					radians,
					controls: c,
				} => OracleOperation::Phase {
					radians: radians.to_bits(),
					controls: controls(c),
				},
				Operation::Numerical {
					matrix,
					targets,
					controls: c,
				} => OracleOperation::Matrix {
					matrix: MatrixData::encode(matrix),
					targets: targets.iter().map(|q| q.index()).collect(),
					controls: controls(c),
				},
				Operation::Oracle {
					fragment,
					targets,
					controls: c,
				} => OracleOperation::Oracle {
					body: Box::new(Self::encode(fragment)?),
					targets: targets.iter().map(|q| q.index()).collect(),
					controls: controls(c),
				},
				Operation::Barrier { qubits } => OracleOperation::Barrier {
					qubits: qubits.iter().map(|q| q.index()).collect(),
				},
				_ => return Err(invalid("effectful oracle")),
			});
		}
		Ok(Self {
			qubits: fragment.num_qubits(),
			tolerance: fragment.admission_tolerance().to_bits(),
			adjoint: fragment.is_adjoint(),
			operations,
		})
	}
	#[expect(
		clippy::items_after_statements,
		reason = "Operand remapping helpers are scoped to artifact reconstruction"
	)]
	pub(super) fn decode(self, limits: ArtifactLimits, depth: usize) -> Result<OracleFragment> {
		if depth > limits.compile.call_depth
			|| self.qubits > limits.compile.qubits
			|| self.operations.len() > limits.compile.nodes
		{
			return Err(ArtifactError::Budget);
		}
		let mut builder = QuantumRegionBuilder::new(self.qubits, 0)?;
		fn qs(b: &QuantumRegionBuilder, values: Vec<usize>) -> Result<Vec<crate::QubitId>> {
			values
				.into_iter()
				.map(|q| b.qubit(q).map_err(Into::into))
				.collect()
		}
		fn cs(b: &QuantumRegionBuilder, values: Vec<(usize, bool)>) -> Result<Vec<Control>> {
			values
				.into_iter()
				.map(|(q, positive)| {
					Ok(Control::new(
						b.qubit(q)?,
						if positive {
							ControlState::One
						} else {
							ControlState::Zero
						},
					))
				})
				.collect()
		}
		for operation in self.operations {
			match operation {
				OracleOperation::Gate {
					kind,
					parameters,
					targets,
					controls,
				} => {
					let gate = Gate::from_bound(&BoundGate::from_kind(
						kind,
						&parameters
							.into_iter()
							.map(f64::from_bits)
							.collect::<Vec<_>>(),
					)?)?;
					builder.gate(gate, &qs(&builder, targets)?, &cs(&builder, controls)?)?;
				}
				OracleOperation::Phase { radians, controls } => {
					builder.global_phase(
						Angle::radians(f64::from_bits(radians)).map_err(invalid)?,
						&cs(&builder, controls)?,
					)?;
				}
				OracleOperation::Matrix {
					matrix,
					targets,
					controls,
				} => {
					builder.numerical(
						matrix.decode(limits)?,
						&qs(&builder, targets)?,
						&cs(&builder, controls)?,
					)?;
				}
				OracleOperation::Oracle {
					body,
					targets,
					controls,
				} => {
					builder.oracle(
						&body.decode(limits, depth.saturating_add(1))?,
						&qs(&builder, targets)?,
						&cs(&builder, controls)?,
					)?;
				}
				OracleOperation::Barrier { qubits } => {
					builder.barrier(&qs(&builder, qubits)?)?;
				}
			}
		}
		let fragment = OracleFragment::from_program(
			builder.finish()?.bind(&[])?,
			f64::from_bits(self.tolerance),
			MatrixPolicy {
				max_bytes: limits.matrix_bytes,
			},
		)?;
		Ok(if self.adjoint {
			fragment.adjoint()
		} else {
			fragment
		})
	}
}
