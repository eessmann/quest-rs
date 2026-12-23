use super::{Endpoint, Products, Step};
use crate::{Error, Gate, Instruction, MatrixPolicy, Operation, QuantumRegionBuilder};
use googletest::{Result, prelude::*};
use std::sync::Arc;

#[gtest]
fn checker_requires_a_complete_ordered_partition_and_the_recorded_factor_order() -> Result<()> {
	let mut b = QuantumRegionBuilder::new(2, 0)?;
	let a = b.gate(Gate::H, &[b.qubit(0)?], &[])?;
	let z = b.gate(Gate::Z, &[b.qubit(1)?], &[])?;
	b.depend(a, z)?;
	let source = b.finish()?.bind(&[])?;
	let [first, second] = source.instructions() else {
		return fail!("two source gates required");
	};
	let (product, _) =
		crate::NumericalPasses::fuse(source.clone(), crate::FusionOptions::default())?;
	let [result] = product.instructions() else {
		return fail!("adjacent explicit dependency should contract");
	};
	let check = |ids: &[crate::OccurrenceId], from: &Instruction, to: &Instruction| {
		Products(vec![Step {
			earlier: from.into(),
			later: to.into(),
			result: result.into(),
		}])
		.verify(
			&source,
			ids.iter().copied(),
			product.instructions(),
			product.provenance(),
		)
	};
	check(&[a, z], first, second)?;
	for ids in [&[a][..], &[a, a], &[a, z, a], &[z, a]] {
		expect_true!(check(ids, first, second).is_err());
	}
	expect_true!(check(&[a, z], second, first).is_err());
	expect_true!(check(&[a, z], first, first).is_err());
	expect_true!(
		Products::new(0)?
			.verify(
				&source,
				[a, z].into_iter(),
				product.instructions(),
				product.provenance()
			)
			.is_err()
	);
	let reversed = [second.clone(), first.clone()];
	expect_true!(matches!(
		Products::new(0)?.verify(&source, [z, a].into_iter(), &reversed, source.provenance()),
		Err(Error::Cycle)
	));
	Ok(())
}

#[gtest]
fn reversed_internal_edge_fails_even_when_history_agrees_with_the_proposed_order() -> Result<()> {
	let mut b = QuantumRegionBuilder::new(2, 0)?;
	let a = b.gate(Gate::X, &[b.qubit(0)?], &[])?;
	let z = b.gate(Gate::Z, &[b.qubit(1)?], &[])?;
	b.depend(a, z)?;
	let source = b.finish()?.bind(&[])?;
	let [first, second] = source.instructions() else {
		return fail!("two source gates required");
	};
	let mut history = source.provenance().clone();
	let bad = history.rewrite(&[second.provenance(), first.provenance()], usize::MAX)?;
	let output = Instruction {
		provenance: bad,
		operation: Operation::Numerical {
			matrix: crate::BoundGate::X.matrix(MatrixPolicy::default())?,
			targets: first.operation().operands().targets().into(),
			controls: Arc::from([]),
		},
		..second.clone()
	};
	let trace = Products(vec![Step {
		earlier: second.into(),
		later: first.into(),
		result: Endpoint::from(&output),
	}]);
	expect_true!(matches!(
		trace.verify(&source, [z, a].into_iter(), &[output], &history),
		Err(Error::Cycle)
	));
	Ok(())
}

#[gtest]
fn a_supplied_matrix_cannot_move_past_a_gate_even_on_disjoint_wires() -> Result<()> {
	let mut b = QuantumRegionBuilder::new(3, 0)?;
	let a = b.gate(Gate::H, &[b.qubit(0)?], &[])?;
	let matrix = crate::BoundGate::X.matrix(MatrixPolicy::default())?;
	let m = b.numerical(matrix, &[b.qubit(1)?], &[])?;
	let z = b.gate(Gate::Z, &[b.qubit(2)?], &[])?;
	let source = b.finish()?.bind(&[])?;
	let [first, middle, last] = source.instructions() else {
		return fail!("three source occurrences required");
	};
	let crossed = [last.clone(), middle.clone(), first.clone()];
	expect_true!(
		Products::new(0)?
			.verify(
				&source,
				[z, m, a].into_iter(),
				&crossed,
				source.provenance()
			)
			.is_err()
	);
	Ok(())
}
