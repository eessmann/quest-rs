use googletest::prelude::*;
use num_complex::Complex64;
use quest_language::{
	matrix::{KrausChannel, MatrixPolicy, NumericalOperator},
	quantum::{
		DependencyEdge, DependencyKind, Error, Gate, Instruction, Operation, OracleFragment,
		ProgramLimits, ProvenanceGraph, QuantumRegion, QuantumRegionBuilder, RetainedStorage,
		SemanticOperation, VerifiedFusionOrder,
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
fn channel_admission_requires_uniform_dimensions_and_keeps_the_supplied_tolerance() -> Result<()> {
	let policy = MatrixPolicy::default();
	let identity = scaled_identity(1.0)?;
	let two_qubits =
		NumericalOperator::from_fn(4, policy, |row, col| Complex64::from(f64::from(row == col)))?;
	expect_true!(KrausChannel::new(vec![], 0.0, policy).is_err());
	expect_true!(KrausChannel::new(vec![identity.clone(), two_qubits], 1.0, policy).is_err());
	for tolerance in [-1.0, f64::NAN, f64::INFINITY] {
		expect_true!(KrausChannel::new(vec![identity.clone()], tolerance, policy).is_err());
	}
	let signed = KrausChannel::new(vec![identity], -0.0, policy)?;
	expect_eq!(signed.tolerance().to_bits(), (-0.0_f64).to_bits());
	let near = scaled_identity(0.999)?;
	expect_true!(KrausChannel::new(vec![near.clone()], 0.002, policy).is_err());
	let accepted = KrausChannel::new(vec![near.clone()], 0.003, policy)?;
	expect_eq!(accepted.tolerance().to_bits(), 0.003_f64.to_bits());
	expect_eq!(accepted.num_qubits(), 1);
	expect_eq!(accepted.dimension(), 2);
	expect_eq!(
		accepted.operators().first().or_fail()?.storage(),
		near.storage()
	);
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
		matches!(channel.operation(), Operation::Channel { channel, .. } if channel.operators().len() == 4)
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
		VerifiedFusionOrder::verify(
			&bound,
			&bound
				.instructions()
				.iter()
				.map(Instruction::id)
				.collect::<Vec<_>>(),
			instructions,
			dependencies,
			provenance,
		),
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
	use quest_language::QuantumPayload;
	let matrix = scaled_identity(0.5)?;
	let repeated = vec![matrix; 4];
	expect_true!(
		KrausChannel::new(repeated.clone(), 0.0, MatrixPolicy { max_bytes: 255 }).is_err()
	);
	let channel = KrausChannel::new(repeated, 0.0, MatrixPolicy { max_bytes: 256 })?;
	let payload = QuantumPayload::Channel(channel);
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
fn a_single_x_cannot_be_replaced_by_an_identity_matrix() -> Result<()> {
	let mut builder = builder(128)?;
	let q = builder.qubit(0)?;
	let id = builder.gate(Gate::X, &[q], &[])?;
	let source = builder.finish()?.bind(&[])?;
	let mut instructions = source.instructions().to_vec();
	instructions.first_mut().ok_or(Error::InvalidId)?.operation = Operation::Numerical {
		matrix: scaled_identity(1.0)?,
		targets: [q].into(),
		controls: [].into(),
	};
	expect_true!(
		VerifiedFusionOrder::verify(
			&source,
			&[id],
			instructions,
			vec![],
			source.provenance_arc().clone()
		)
		.is_err()
	);
	Ok(())
}

#[gtest]
fn a_product_needs_ordered_factors_and_keeps_external_dependency_reasons() -> Result<()> {
	let mut builder = QuantumRegionBuilder::new(2, 0)?;
	let q = builder.qubit(0)?;
	let first = builder.gate(Gate::X, &[q], &[])?;
	let second = builder.gate(Gate::X, &[q], &[])?;
	let last = builder.gate(Gate::T, &[builder.qubit(1)?], &[])?;
	builder.depend(second, last)?;
	let source = builder.finish()?.bind(&[])?;
	let [x, y, t] = source.instructions() else {
		return fail!("expected three factors");
	};
	let mut graph = ProvenanceGraph::edit(source.provenance_arc().clone(), usize::MAX)?;
	let mut product = x.clone();
	product.provenance = graph.rewrite(&[x.provenance, y.provenance], usize::MAX)?;
	product.operation = Operation::Numerical {
		matrix: scaled_identity(1.0)?,
		targets: [q].into(),
		controls: [].into(),
	};
	let verify = |order: &[_], kind| {
		VerifiedFusionOrder::verify(
			&source,
			order,
			vec![product.clone(), t.clone()],
			vec![DependencyEdge {
				before: first,
				after: last,
				kind,
			}],
			graph.clone().into(),
		)
	};
	let order = [first, second, last];
	verify(&order, DependencyKind::Explicit)?;
	expect_true!(verify(&order, DependencyKind::Stochastic).is_err());
	expect_true!(verify(&[second, first, last], DependencyKind::Explicit).is_err());
	expect_true!(verify(&[first, first, last], DependencyKind::Explicit).is_err());
	Ok(())
}

#[gtest]
fn the_same_order_and_history_admit_both_phases_for_inspection_only() -> Result<()> {
	let mut program = QuantumRegionBuilder::with_limits(
		1,
		0,
		ProgramLimits {
			max_operations: 2,
			max_matrix_bytes: 128,
			..ProgramLimits::default()
		},
	)?;
	let q = program.qubit(0)?;
	let first = program.gate(Gate::X, &[q], &[])?;
	let second = program.gate(Gate::X, &[q], &[])?;
	program.depend(first, second)?;
	let bound = program.finish()?.bind(&[])?;
	let mut instructions = bound.instructions().to_vec();
	let mut history = ProvenanceGraph::edit(bound.provenance_arc().clone(), usize::MAX)?;
	let later = instructions.pop().ok_or(Error::InvalidId)?;
	let product = instructions.first_mut().ok_or(Error::InvalidId)?;
	product.provenance = history.rewrite(&[product.provenance, later.provenance], usize::MAX)?;
	let history = std::sync::Arc::new(history);
	// X·X acts as I. Replacing only its entries by −I reverses every
	// amplitude. Neither structural witness authorizes publication.
	for scale in [1.0, -1.0] {
		let matrix = scaled_identity(scale)?;
		let key = matrix.storage();
		let mut proposed = product.clone();
		proposed.operation = Operation::Numerical {
			matrix,
			targets: [q].into(),
			controls: [].into(),
		};
		let order = VerifiedFusionOrder::verify(
			&bound,
			&[first, second],
			vec![proposed],
			vec![],
			history.clone(),
		)?;
		expect_eq!(order.matrix_bytes(), 128);
		let mut storage = RetainedStorage::default();
		order.retained_bytes_with(&mut storage)?;
		drop(order);
		expect_eq!(storage.matrices().next(), Some(&key));
	}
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
	let order = VerifiedFusionOrder::verify(&source, &[], vec![], vec![], history)?;
	expect_eq!(order.matrix_bytes(), 0);
	expect_eq!(order.storage_walk_bytes(), 0);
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
				channel: KrausChannel::new(kraus, 0.0, MatrixPolicy::default())?,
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
fn exact_rewrite_check_rejects_lost_mandatory_edge_and_fabricated_numerical_op() -> Result<()> {
	let mut program = builder(256)?;
	let q = program.qubit(0)?;
	let bit = program.bit(0)?;
	program.measure(q, bit)?;
	program.gate_if(bit, true, Gate::X, &[q], &[])?;
	let bound = program.finish()?.bind(&[])?;
	let history = bound.provenance_arc().clone();
	let instructions = bound.instructions().to_vec();
	expect_true!(matches!(
		bound.check_exact_rewrite(&instructions, &[], &history),
		Err(Error::Unsupported("lost mandatory dependency"))
	));
	let dependencies = bound.dependencies().to_vec();
	let mut fabricated = instructions;
	let mut history = ProvenanceGraph::edit(history, usize::MAX)?;
	fabricated.push(quest_language::quantum::Instruction {
		id: history.allocate_occurrence()?,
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
		bound.check_exact_rewrite(&fabricated, &dependencies, &history),
		Err(Error::Unsupported(_))
	));
	Ok(())
}
