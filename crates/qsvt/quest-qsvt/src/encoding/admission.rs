//! Admission of a closed coherent source. Weakening preserves its identity.
use super::{ExplicitUnitaryPremise, Left, LogicalSpace, OracleUnitarityEvidence, Right, builder};
use crate::{Error, NumericalPolicy, materialize::routine};
use quest_compile::{
	Numerical, Routine,
	language::{routine::inspect, semantic::CompileLimits},
};

pub(super) fn admit_oracle(
	oracle: impl Into<Routine<Numerical>>,
	left: &LogicalSpace<Left>,
	right: &LogicalSpace<Right>,
	policy: NumericalPolicy,
	premise: Option<ExplicitUnitaryPremise>,
) -> routine::Result<(Routine<Numerical>, OracleUnitarityEvidence)> {
	let oracle = oracle.into();
	if oracle.num_angles() != 0 {
		return Err(Error::Encoding("unbound oracle angles").into());
	}
	let spaces = builder::space_bytes(oracle.num_qubits(), left, right)?;
	let limits = CompileLimits {
		storage_bytes: policy
			.max_bytes
			.checked_sub(spaces)
			.ok_or(Error::Budget("encoding storage"))?,
		..CompileLimits::default()
	};
	inspect::retain_handle(
		&oracle,
		&mut quest_compile::language::quantum::RetainedStorage::default(),
		limits,
	)
	.map_err(|_| Error::Budget("encoding retained storage"))?;
	let evidence = if let Some(premise) = premise {
		OracleUnitarityEvidence::Assumed(premise)
	} else {
		let matrix = routine::materialize_oracle(&oracle, policy)?;
		builder::measure(matrix.as_ref(), policy)?
	};
	Ok((oracle, evidence))
}

#[cfg(test)]
mod tests {
	use super::{CompileLimits, admit_oracle};
	use crate::{
		NumericalPolicy,
		encoding::{ExplicitUnitaryPremise, LogicalSpace, OracleUnitarityEvidence},
	};
	use googletest::prelude::*;
	use quest_compile::{Angle, Gate, QuantumRegionBuilder, Routine, Unitary};

	#[gtest]
	fn premise_changes_only_the_whole_oracle_measurement() -> Result<()> {
		let premise = ExplicitUnitaryPremise::new("X is a permutation")?;
		let policy = NumericalPolicy { max_bytes: 16_384 };
		let mut builder = QuantumRegionBuilder::new(30, 0)?;
		builder.gate(Gate::X, &[builder.qubit(29)?], &[])?;
		let x = Routine::<Unitary>::from_bound(
			&builder.finish()?.bind(&[])?,
			CompileLimits::default(),
		)?;
		let left = LogicalSpace::coordinates(1 << 30, &[7, 2], policy)?;
		let right = LogicalSpace::coordinates(1 << 30, &[3], policy)?;
		let (retained, evidence) =
			admit_oracle(x.clone(), &left, &right, policy, Some(premise.clone()))?;
		expect_true!(matches!(evidence, OracleUnitarityEvidence::Assumed(_)));
		expect_true!(retained.same_entry(&x));
		expect_true!(admit_oracle(x.clone(), &left, &right, policy, None).is_err());

		let mut builder = QuantumRegionBuilder::new(30, 0)?;
		let parameter = Angle::parameter(builder.parameter("t")?)?;
		builder.global_phase(parameter, &[])?;
		let source = Routine::<Unitary>::from_region(&builder.finish()?, CompileLimits::default())?;
		for assumption in [None, Some(premise)] {
			expect_true!(matches!(
				admit_oracle(source.clone(), &left, &right, policy, assumption.clone()),
				Err(crate::materialize::routine::Failure::Model(
					crate::Error::Encoding("unbound oracle angles")
				))
			));
			let mismatch = LogicalSpace::coordinates(2, &[0], policy)?;
			expect_true!(matches!(
				admit_oracle(x.clone(), &left, &mismatch, policy, assumption),
				Err(crate::materialize::routine::Failure::Model(
					crate::Error::Encoding(_)
				))
			));
		}
		Ok(())
	}

	#[gtest]
	fn whole_oracle_measurement_is_separate_from_matrix_admission() -> Result<()> {
		use crate::Complex64 as C;
		use quest_compile::{Numerical, NumericalOperator, language::quantum::RetainedStorage};
		let policy = NumericalPolicy::default();
		let op = NumericalOperator::from_view(
			faer::mat![
				[C::from(1.000_000_000_000_4), C::default()],
				[C::default(), C::from(1.)]
			]
			.as_ref(),
			policy.matrix_policy(),
		)?;
		let mut builder = QuantumRegionBuilder::new(1, 0)?;
		builder.numerical(op, &[builder.qubit(0)?], &[])?;
		let source = Routine::<Numerical>::from_bound(
			&builder.finish()?.bind(&[])?,
			1e-12,
			policy.matrix_policy(),
			CompileLimits::default(),
		)?;
		let left = LogicalSpace::coordinates(2, &[1, 0], policy)?;
		let right = LogicalSpace::coordinates(2, &[0], policy)?;
		let (_, evidence) = admit_oracle(source.clone(), &left, &right, policy, None)?;
		expect_true!(
			matches!(evidence,OracleUnitarityEvidence::Measured{residual} if residual>0.0 && residual<=1e-12)
		);
		let ten = source.repeat(10)?;
		expect_true!(matches!(
			admit_oracle(ten.clone(), &left, &right, policy, None),
			Err(crate::materialize::routine::Failure::Model(
				crate::Error::Residual {
					operation: "whole oracle unitarity",
					..
				}
			))
		));
		let premise = ExplicitUnitaryPremise::new("The intended operator is identity.")?;
		let (stored, _) = admit_oracle(ten, &left, &right, policy, Some(premise.clone()))?;

		let mut walk = RetainedStorage::default();
		let limits = CompileLimits::default();
		let remaining = super::inspect::retain_handle(&source, &mut walk, limits)?;
		let shared = super::inspect::retain_handle(&stored, &mut walk, remaining)?;
		expect_eq!(shared.storage_bytes, remaining.storage_bytes);
		let fit = limits
			.storage_bytes
			.checked_sub(remaining.storage_bytes)
			.and_then(|bytes| bytes.checked_add(left.storage_bytes().ok()?))
			.and_then(|bytes| bytes.checked_add(right.storage_bytes().ok()?))
			.or_fail()?;
		admit_oracle(
			stored.clone(),
			&left,
			&right,
			NumericalPolicy { max_bytes: fit },
			Some(premise.clone()),
		)?;
		expect_true!(
			admit_oracle(
				stored,
				&left,
				&right,
				NumericalPolicy {
					max_bytes: fit.saturating_sub(1)
				},
				Some(premise)
			)
			.is_err()
		);
		Ok(())
	}
}
