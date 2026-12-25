use googletest::prelude::*;
use num_complex::Complex64;
use quest_language::{
	matrix::{MatrixPolicy, NumericalOperator},
	quantum::{
		Error, Gate, Operation, OracleFragment, ProgramLimits, QuantumRegion, QuantumRegionBuilder,
		RetainedStorage, SemanticOperation,
	},
};

fn builder(max_matrix_bytes: usize) -> quest_language::quantum::Result<QuantumRegionBuilder> {
	QuantumRegionBuilder::with_limits(
		1,
		1,
		ProgramLimits {
			max_matrix_bytes,
			..ProgramLimits::default()
		},
	)
}

fn scaled_identity(scale: f64) -> quest_language::quantum::Result<NumericalOperator> {
	Ok(NumericalOperator::from_fn(
		2,
		MatrixPolicy::default(),
		|r, c| Complex64::new(if r == c { scale } else { 0.0 }, 0.0),
	)?)
}

#[gtest]
fn a_clone_fits_the_original_budget_while_equal_independent_storage_needs_more() -> Result<()> {
	let mut program = builder(128)?;
	let q = program.qubit(0)?;
	let first = scaled_identity(1.0)?;
	let second = scaled_identity(1.0)?;
	program.numerical(first.clone(), &[q], &[])?;
	expect_true!(matches!(
		program.numerical(second.clone(), &[q], &[]),
		Err(Error::Budget(_))
	));
	expect_true!(matches!(
		program.numerical(second, &[q], &[]),
		Err(Error::Budget(_))
	));
	program.numerical(first, &[q], &[])?;
	expect_eq!(program.finish()?.bind(&[])?.instructions().len(), 2);
	Ok(())
}

#[gtest]
fn channel_counts_every_application_and_releases_gram_scratch() -> Result<()> {
	let half = scaled_identity(0.5)?;
	let kraus = vec![half.clone(); 4];
	// Four applications contribute exactly one identity to the sum.
	let mut short = builder(255)?;
	let q = short.qubit(0)?;
	expect_true!(matches!(
		short.channel(kraus.clone(), &[q], 0.0),
		Err(Error::Budget(_))
	));
	short.numerical(scaled_identity(1.0)?, &[q], &[])?;
	expect_true!(matches!(
		short.numerical(half.clone(), &[q], &[]),
		Err(Error::Budget(_))
	));

	let mut exact = builder(256)?;
	let q = exact.qubit(0)?;
	expect_true!(matches!(
		exact.channel(vec![scaled_identity(0.5)?], &[q], 0.0),
		Err(Error::ChannelCompleteness { .. })
	));
	exact.numerical(half, &[q], &[])?;
	exact.channel(kraus, &[q], 0.0)?;
	exact.numerical(scaled_identity(1.0)?, &[q], &[])?;
	let bound = exact.finish()?.bind(&[])?;
	expect_eq!(bound.instructions().len(), 3);
	let channel = bound.instructions().get(1).ok_or(Error::InvalidId)?;
	expect_true!(
		matches!(channel.operation(), quest_language::quantum::Operation::Channel { kraus, .. } if kraus.len() == 4)
	);
	Ok(())
}

fn oracle(matrices: &[NumericalOperator]) -> quest_language::quantum::Result<OracleFragment> {
	let mut body = QuantumRegionBuilder::new(1, 0)?;
	let q = body.qubit(0)?;
	for matrix in matrices {
		body.numerical(matrix.clone(), &[q], &[])?;
	}
	OracleFragment::from_program(body.finish()?.bind(&[])?, 0.0, MatrixPolicy::default())
}

#[gtest]
fn nested_oracles_charge_only_new_bodies_and_allocations_after_admission() -> Result<()> {
	let matrix = scaled_identity(1.0)?;
	let independent = scaled_identity(1.0)?;
	let inner = oracle(&[matrix.clone(), matrix.clone()])?;
	let different = oracle(&[matrix.clone(), independent.clone()])?;
	expect_eq!(
		OracleFragment::shared_storage_bytes([&different])?,
		OracleFragment::shared_storage_bytes([&inner])?
			.checked_add(128)
			.ok_or(Error::Budget("test"))?
	);
	let mut nested = builder(128)?;
	let q = nested.qubit(0)?;
	nested.oracle(&inner, &[q], &[])?;
	nested.oracle(&inner.adjoint(), &[q], &[])?;
	let outer =
		OracleFragment::from_program(nested.finish()?.bind(&[])?, 0.0, MatrixPolicy::default())?;

	let mut program = builder(128)?;
	let q = program.qubit(0)?;
	expect_true!(matches!(
		program.oracle(&different, &[q], &[]),
		Err(Error::Budget(_))
	));
	program.oracle(&outer, &[q], &[])?;
	program.oracle(&inner, &[q], &[])?;
	program.numerical(matrix, &[q], &[])?;
	expect_true!(matches!(
		program.numerical(independent, &[q], &[]),
		Err(Error::Budget(_))
	));
	expect_eq!(
		program.finish()?.bind(&[])?.plan()?.oracle_query_count()?,
		4
	);
	Ok(())
}

fn conditional_pair(
	first: NumericalOperator,
	second: NumericalOperator,
) -> quest_language::quantum::Result<QuantumRegion> {
	let mut program = builder(128)?;
	let q = program.qubit(0)?;
	let bit = program.bit(0)?;
	program.numerical(first, &[q], &[])?;
	program.gate_if(bit, true, Gate::X, &[q], &[])?;
	let source = program.finish()?;
	let mut occurrences = source.occurrences().clone();
	occurrences.get_mut(1).ok_or(Error::InvalidId)?.operation = SemanticOperation::Conditional {
		bit,
		expected: true,
		operation: Box::new(SemanticOperation::Numerical {
			matrix: second,
			targets: [q].into(),
			controls: [].into(),
		}),
	};
	QuantumRegion::from_parts(
		source.owner(),
		1,
		1,
		vec![],
		occurrences,
		vec![],
		source.limits(),
		source.provenance_arc().clone(),
	)
}

#[gtest]
fn reconstructed_conditional_cannot_spend_operand_allowance_on_another_matrix() -> Result<()> {
	let first = scaled_identity(1.0)?;
	let second = scaled_identity(1.0)?;
	expect_true!(matches!(
		conditional_pair(first.clone(), second.clone()),
		Err(Error::Budget(_))
	));
	let region = conditional_pair(first.clone(), first)?;
	let bound = region.bind(&[])?;
	let mut instructions = bound.instructions().to_vec();
	let Operation::Conditional { operation, .. } =
		&mut instructions.get_mut(1).ok_or(Error::InvalidId)?.operation
	else {
		return Err(Error::InvalidId.into());
	};
	let Operation::Numerical { matrix, .. } = operation.as_mut() else {
		return Err(Error::InvalidId.into());
	};
	*matrix = second;
	let provenance = bound.provenance_arc().clone();
	let dependencies = bound.dependencies().to_vec();
	expect_true!(matches!(
		quest_language::quantum::VerifiedFusionOrder::verify(
			&bound,
			instructions,
			dependencies,
			provenance,
		)
		.and_then(|order| bound.into_fused(order)),
		Err(Error::Budget(_))
	));
	Ok(())
}

fn alias_totals(references: &[bool]) -> Result<()> {
	let matrix = scaled_identity(1.0)?;
	let other = scaled_identity(1.0)?;
	let mut program = builder(256)?;
	let q = program.qubit(0)?;
	program.numerical(matrix.clone(), &[q], &[])?;
	for &independent in references {
		let allocation = if independent { &other } else { &matrix };
		program.numerical(allocation.clone(), &[q], &[])?;
	}
	let source = program.finish()?;
	let expected = if references.contains(&true) { 256 } else { 128 };
	verify_that!(source.matrix_bytes(), eq(expected))?;
	let bound = source.clone().bind(&[])?;
	verify_that!(bound.matrix_bytes(), eq(expected))?;
	verify_that!(bound.storage_walk_work(), ge(references.len()))?;
	verify_that!(bound.storage_walk_bytes(), gt(0))?;
	let mut seen = RetainedStorage::default();
	verify_that!(
		source.retained_bytes_with(&mut seen)?,
		eq(source.retained_bytes()?)
	)?;
	let added = bound.retained_bytes_with(&mut seen)?;
	verify_that!(
		added.checked_add(expected),
		some(eq(bound.retained_bytes()?))
	)?;
	verify_that!(seen.matrix_bytes(), eq(expected))?;
	drop(source);
	drop(bound);
	verify_that!(
		seen.matrices().any(|key| *key == matrix.storage()),
		eq(true)
	)?;
	verify_that!(
		seen.matrices().any(|key| *key == other.storage()),
		eq(references.contains(&true))
	)?;
	Ok(())
}

#[gtest]
fn source_and_bound_share_distinct_storage_but_retain_each_operand() {
	let cases = proptest::collection::vec(proptest::bool::ANY, 0..18);
	let result = proptest::test_runner::TestRunner::deterministic().run(&cases, |references| {
		alias_totals(&references)
			.map_err(|error| proptest::test_runner::TestCaseError::fail(error.to_string()))
	});
	expect_true!(result.is_ok(), "{result:?}");
}

#[gtest]
fn standalone_channel_and_structured_payload_share_only_the_matrix_allocation() -> Result<()> {
	use quest_language::{QuantumPayload, matrix::check_channel};
	let matrix = scaled_identity(0.5)?;
	let repeated = vec![matrix; 4];
	check_channel(&repeated, 0.0, MatrixPolicy { max_bytes: 256 })?;
	expect_true!(check_channel(&repeated, 0.0, MatrixPolicy { max_bytes: 255 }).is_err());
	let payload = QuantumPayload::Channel {
		kraus: repeated.into(),
	};
	let mut storage = RetainedStorage::default();
	let first = payload
		.retained_bytes_with(&mut storage)
		.ok_or(Error::Budget("payload"))?;
	let second = payload
		.retained_bytes_with(&mut storage)
		.ok_or(Error::Budget("payload"))?;
	expect_eq!(payload.retained_bytes(), Some(first));
	expect_ge!(second, size_of::<[NumericalOperator; 4]>());
	expect_eq!(first.checked_sub(second), Some(128));
	expect_eq!(storage.matrix_bytes(), 128);
	Ok(())
}

#[gtest]
fn exact_fit_replacement_refreshes_the_published_allocation_keys() -> Result<()> {
	let mut program = QuantumRegionBuilder::with_limits(
		1,
		0,
		ProgramLimits {
			max_operations: 1,
			max_matrix_bytes: 128,
			..ProgramLimits::default()
		},
	)?;
	let q = program.qubit(0)?;
	program.gate(Gate::X, &[q], &[])?;
	let bound = program.finish()?.bind(&[])?;
	let mut instructions = bound.instructions().to_vec();
	let matrix = scaled_identity(1.0)?;
	let key = matrix.storage();
	instructions.first_mut().ok_or(Error::InvalidId)?.operation = Operation::Numerical {
		matrix,
		targets: [q].into(),
		controls: [].into(),
	};
	let history = bound.provenance_arc().clone();
	let order = quest_language::quantum::VerifiedFusionOrder::verify(
		&bound,
		instructions,
		vec![],
		history,
	)?;
	let replaced = bound.into_fused(order)?;
	expect_eq!(replaced.matrix_bytes(), 128);
	let mut storage = RetainedStorage::default();
	replaced.retained_bytes_with(&mut storage)?;
	drop(replaced);
	expect_eq!(storage.matrices().next(), Some(&key));
	Ok(())
}

#[gtest]
fn empty_replacement_has_no_matrix_or_operation_charge() -> Result<()> {
	let source = QuantumRegionBuilder::with_limits(
		1,
		0,
		ProgramLimits {
			max_operations: 0,
			max_matrix_bytes: 0,
			..ProgramLimits::default()
		},
	)?
	.finish()?
	.bind(&[])?;
	let history = source.provenance_arc().clone();
	let order =
		quest_language::quantum::VerifiedFusionOrder::verify(&source, vec![], vec![], history)?;
	let replaced = source.into_fused(order)?;
	expect_eq!(replaced.matrix_bytes(), 0);
	expect_eq!(replaced.storage_walk_bytes(), 0);
	Ok(())
}

#[gtest]
fn nested_conditional_emits_classical_stochastic_and_density_requirements() -> Result<()> {
	let half = scaled_identity(0.5)?;
	let kraus: Vec<_> = vec![half; 4];
	let mut program = builder(256)?;
	let q = program.qubit(0)?;
	let bit = program.bit(0)?;
	program.measure(q, bit)?;
	program.gate_if(bit, true, Gate::X, &[q], &[])?;
	program.reset(q)?;
	let source = program.finish()?;
	let mut occurrences = source.occurrences().clone();
	occurrences.get_mut(1).ok_or(Error::InvalidId)?.operation = SemanticOperation::Conditional {
		bit,
		expected: true,
		operation: Box::new(SemanticOperation::Conditional {
			bit,
			expected: true,
			operation: Box::new(SemanticOperation::Channel {
				kraus: kraus.into(),
				targets: [q].into(),
			}),
		}),
	};
	let nested = QuantumRegion::from_parts(
		source.owner(),
		1,
		1,
		vec![],
		occurrences,
		vec![],
		source.limits(),
		source.provenance_arc().clone(),
	)?;
	let bound = nested.bind(&[])?;
	let plan = bound.plan()?;
	expect_true!(plan.requires_density_matrix());
	expect_eq!(plan.stochastic_order().len(), 3);
	expect_true!(
		plan.dependencies()
			.iter()
			.any(|edge| edge.kind == quest_language::quantum::DependencyKind::Stochastic)
	);
	Ok(())
}

#[gtest]
fn publish_exact_rewrite_rejects_lost_mandatory_edge_and_fabricated_numerical_op() -> Result<()> {
	let mut program = builder(256)?;
	let q = program.qubit(0)?;
	let bit = program.bit(0)?;
	program.measure(q, bit)?;
	program.gate_if(bit, true, Gate::X, &[q], &[])?;
	let bound = program.finish()?.bind(&[])?;
	let history = bound.provenance_arc().clone();
	let instructions = bound.instructions().to_vec();
	expect_true!(matches!(
		bound
			.clone()
			.publish_exact_rewrite(instructions.clone(), vec![], history.clone()),
		Err(Error::Unsupported("lost mandatory dependency"))
	));
	let dependencies = bound.dependencies().to_vec();
	let mut fabricated = instructions;
	fabricated.push(quest_language::quantum::Instruction {
		id: quest_language::quantum::OccurrenceId {
			owner: bound
				.instructions()
				.first()
				.ok_or(Error::InvalidId)?
				.id
				.owner,
			index: 99,
		},
		provenance: fabricated.first().ok_or(Error::InvalidId)?.provenance,
		source: None,
		operation: Operation::Numerical {
			matrix: scaled_identity(1.0)?,
			targets: [q].into(),
			controls: [].into(),
		},
		angle_targets: [].into(),
	});
	expect_true!(matches!(
		bound.publish_exact_rewrite(fabricated, dependencies, history),
		Err(Error::Unsupported(_))
	));
	Ok(())
}
