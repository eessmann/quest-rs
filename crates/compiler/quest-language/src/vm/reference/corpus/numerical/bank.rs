//! Cargo builds two instances of the language crate. Reconstruct the actual
//! inputs to the checked linker from frontend values, independently of SSA.
use super::{Plan, ScalarValue};
use crate::{Angle, KrausChannel, MatrixPolicy, NumericalOperator, QuantumPayload, ssa::Captures};
use googletest::prelude::*;
use std::collections::BTreeMap;

fn operator(original: &quest_compile::NumericalOperator) -> Result<NumericalOperator> {
	let policy = MatrixPolicy::default();
	let matrix = NumericalOperator::from_view(original.view(), policy)?;
	Ok(if let Some(evidence) = original.unitary_evidence() {
		matrix.admit_unitary(evidence.tolerance(), policy, usize::MAX)?
	} else {
		matrix
	})
}

fn payload(value: &quest_compile::QuantumPayload) -> Result<QuantumPayload> {
	Ok(match value {
		quest_compile::QuantumPayload::Matrix {
			matrix,
			control_states,
		} => QuantumPayload::Matrix {
			matrix: operator(matrix)?,
			control_states: control_states.clone(),
		},
		quest_compile::QuantumPayload::Channel(channel) => {
			QuantumPayload::Channel(KrausChannel::new(
				channel
					.operators()
					.iter()
					.map(operator)
					.collect::<Result<_>>()?,
				channel.tolerance(),
				MatrixPolicy::default(),
			)?)
		}
	})
}

pub(super) fn from_plan(plan: &Plan, scalars: &[ScalarValue]) -> Result<Captures> {
	let mut exact = BTreeMap::new();
	for (&index, angle) in plan.exact_captures() {
		let (radians, pi) = angle.independent_constant_summary().or_fail()?;
		exact.insert(index, Angle::affine(radians.clone(), pi.clone())?);
	}
	let mut quantum = BTreeMap::new();
	for (&index, value) in plan.quantum_payloads() {
		quantum.insert(index, payload(value)?);
	}
	Ok(Captures {
		scalars: scalars.into(),
		exact: exact.into(),
		quantum: quantum.into(),
	})
}
