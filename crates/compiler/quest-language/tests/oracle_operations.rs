//! Admission of standalone coherent operation lists.
use googletest::prelude::*;
use quest_language::{
	matrix::{MatrixPolicy, NumericalOperator},
	quantum::{
		BoundGate, Control, ControlState, Error, Operation, OracleFragment, ProgramLimits,
		QuantumRegionBuilder,
	},
};

#[gtest]
fn standalone_oracles_check_operands_without_a_region_graph() -> Result<()> {
	let local = QuantumRegionBuilder::new(3, 0)?;
	let foreign = QuantumRegionBuilder::new(2, 0)?;
	let (q, control) = (local.qubit(0)?, local.qubit(1)?);
	let gate = |target, predicate| Operation::Gate {
		gate: BoundGate::X,
		targets: [target].into(),
		controls: [Control::new(predicate, ControlState::Zero)].into(),
	};
	let build = |operations| {
		OracleFragment::from_operations(
			2,
			operations,
			ProgramLimits::default(),
			0.0,
			MatrixPolicy::default(),
		)
	};
	let fragment = build(vec![gate(q, control)])?;
	verify_eq!(fragment.num_qubits(), 2)?;
	let [operation] = fragment.operations() else {
		return fail!("expected one controlled operation");
	};
	verify_eq!(operation.operands().targets(), &[q])?;
	verify_eq!(
		operation.operands().controls(),
		&[Control::new(control, ControlState::Zero)]
	)?;
	expect_true!(matches!(
		build(vec![gate(q, q)]),
		Err(Error::DuplicateOperand)
	));
	expect_true!(matches!(
		build(vec![gate(q, local.qubit(2)?)]),
		Err(Error::InvalidId)
	));
	expect_true!(matches!(
		build(vec![gate(q, foreign.qubit(1)?)]),
		Err(Error::InvalidId)
	));
	expect_true!(matches!(
		build(vec![
			gate(q, control),
			gate(foreign.qubit(0)?, foreign.qubit(1)?)
		]),
		Err(Error::InvalidId)
	));
	expect_true!(matches!(
		build(vec![Operation::Reset { qubit: q }]),
		Err(Error::NotUnitary)
	));
	Ok(())
}

#[gtest]
fn standalone_oracles_admit_distinct_storage_and_check_each_matrix() -> Result<()> {
	let builder = QuantumRegionBuilder::new(1, 0)?;
	let q = builder.qubit(0)?;
	let operation = |matrix| Operation::Numerical {
		matrix,
		targets: [q].into(),
		controls: [].into(),
	};
	let build = |operations, max_matrix_bytes, max_bytes| {
		OracleFragment::from_operations(
			1,
			operations,
			ProgramLimits {
				max_matrix_bytes,
				..ProgramLimits::default()
			},
			0.0,
			MatrixPolicy { max_bytes },
		)
	};
	let x = BoundGate::X.matrix(MatrixPolicy::default())?;
	let other = BoundGate::X.matrix(MatrixPolicy::default())?;
	let aliases = vec![operation(x.clone()), operation(x.clone())];
	let fragment = build(aliases.clone(), 128, 256)?;
	verify_eq!(fragment.operations().len(), 2)?;
	verify_that!(fragment.storage_walk_work(), ge(aliases.len()))?;
	verify_that!(fragment.storage_walk_bytes(), gt(0))?;
	expect_true!(matches!(
		build(aliases.clone(), 127, 256),
		Err(Error::Budget(_))
	));
	expect_true!(matches!(build(aliases, 128, 255), Err(Error::Budget(_))));
	expect_true!(matches!(
		build(vec![operation(x), operation(other)], 128, 256),
		Err(Error::Budget(_))
	));
	let zero = NumericalOperator::from_fn(2, MatrixPolicy::default(), |_, _| {
		num_complex::Complex64::default()
	})?;
	expect_true!(matches!(
		build(vec![operation(zero)], 128, 256),
		Err(Error::Unitarity { .. })
	));
	let swap = BoundGate::Swap.matrix(MatrixPolicy::default())?;
	expect_true!(matches!(
		build(vec![operation(swap)], 512, 1024),
		Err(Error::MatrixDimension)
	));
	Ok(())
}
