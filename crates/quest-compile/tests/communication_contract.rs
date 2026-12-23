use googletest::{Result, prelude::*};
use quest_compile::{
	BoundGate, BudgetLedger, CommunicationCost, Control, ControlState, Gate, MatrixPolicy,
	NumericalOperator, OptimizationLimits, OracleFragment, QuantumRegionBuilder,
};

fn trace(builder: QuantumRegionBuilder) -> quest_compile::Result<CommunicationCost> {
	let plan = builder.finish()?.bind(&[])?.plan()?;
	CommunicationCost::from_plan(&plan, &BudgetLedger::new(OptimizationLimits::default()))
}

fn oracle(gates: impl IntoIterator<Item = Gate>) -> quest_compile::Result<OracleFragment> {
	let mut body = QuantumRegionBuilder::new(1, 0)?;
	for gate in gates {
		body.gate(gate, &[body.qubit(0)?], &[])?;
	}
	OracleFragment::from_program(body.finish()?.bind(&[])?, 0.0, MatrixPolicy::default())
}

fn controlled_call(
	fragment: &OracleFragment,
	state: ControlState,
) -> quest_compile::Result<QuantumRegionBuilder> {
	let mut caller = QuantumRegionBuilder::new(2, 0)?;
	let control = Control::new(caller.qubit(0)?, state);
	caller.oracle(fragment, &[caller.qubit(1)?], &[control])?;
	Ok(caller)
}

#[gtest]
fn an_outer_gate_cannot_be_mistaken_for_the_last_oracle_child() -> Result<()> {
	// Both bodies have one child. The outer X acts on the control, while the
	// inner X acts on local wire 0, mapped to the caller's wire 1.
	let mut outside = controlled_call(&oracle([Gate::Id])?, ControlState::One)?;
	outside.gate(Gate::X, &[outside.qubit(0)?], &[])?;
	let inside = controlled_call(&oracle([Gate::X])?, ControlState::One)?;
	expect_ne!(trace(outside)?, trace(inside)?);
	Ok(())
}

#[gtest]
fn identities_and_barriers_are_ignored_inside_and_outside_calls() -> Result<()> {
	let mut body = QuantumRegionBuilder::new(1, 0)?;
	body.gate(Gate::Id, &[body.qubit(0)?], &[])?;
	body.barrier(&[])?;
	body.gate(Gate::H, &[body.qubit(0)?], &[])?;
	let padded =
		OracleFragment::from_program(body.finish()?.bind(&[])?, 0.0, MatrixPolicy::default())?;
	let mut caller = controlled_call(&padded, ControlState::Zero)?;
	caller.barrier(&[])?;
	caller.gate(Gate::Id, &[caller.qubit(1)?], &[])?;
	let simple = controlled_call(&oracle([Gate::H])?, ControlState::Zero)?;
	expect_eq!(trace(caller)?, trace(simple)?);
	Ok(())
}

#[gtest]
fn oracle_traces_preserve_child_order_adjoint_and_signed_controls() -> Result<()> {
	let forward = oracle([Gate::H, Gate::S])?;
	let reversed = oracle([Gate::S, Gate::H])?;
	let original = trace(controlled_call(&forward, ControlState::One)?)?;
	expect_ne!(
		original,
		trace(controlled_call(&reversed, ControlState::One)?)?
	);
	expect_ne!(
		original,
		trace(controlled_call(&forward.adjoint(), ControlState::One)?)?
	);
	expect_ne!(
		original,
		trace(controlled_call(&forward, ControlState::Zero)?)?
	);
	Ok(())
}

fn controlled_matrix(matrix: NumericalOperator) -> quest_compile::Result<CommunicationCost> {
	let mut builder = QuantumRegionBuilder::new(2, 0)?;
	let control = Control::new(builder.qubit(0)?, ControlState::Zero);
	builder.numerical(matrix, &[builder.qubit(1)?], &[control])?;
	trace(builder)
}

#[gtest]
fn dense_matrix_traces_distinguish_native_and_embedded_controls() -> Result<()> {
	let matrix = BoundGate::X.matrix(MatrixPolicy::default())?;
	let admitted = matrix
		.clone()
		.admit_unitary(1e-12, MatrixPolicy::default(), 64)?;
	expect_ne!(controlled_matrix(matrix)?, controlled_matrix(admitted)?);
	Ok(())
}

#[gtest]
fn diagonal_matrix_admission_leaves_control_dispatch_unchanged() -> Result<()> {
	let matrix = BoundGate::Z.matrix(MatrixPolicy::default())?;
	let admitted = matrix
		.clone()
		.admit_unitary(1e-12, MatrixPolicy::default(), 64)?;
	expect_eq!(controlled_matrix(matrix)?, controlled_matrix(admitted)?);
	Ok(())
}
