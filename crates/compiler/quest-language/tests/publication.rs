//! Adversarial schedules at the two finite publication boundaries.
use googletest::prelude::*;
use quest_language::quantum::{
	BoundRegion, Control, ControlState, DependencyEdge, DependencyKind, Error, Gate, Instruction,
	OccurrenceId, ProgramLimits, QuantumRegion, QuantumRegionBuilder, VerifiedFusionOrder,
};

fn source_order(source: &BoundRegion) -> Vec<OccurrenceId> {
	source.instructions().iter().map(Instruction::id).collect()
}

const fn wire_edge(before: OccurrenceId, after: OccurrenceId) -> DependencyEdge {
	DependencyEdge {
		before,
		after,
		kind: DependencyKind::Quantum,
	}
}

fn hadamard_then_t() -> quest_language::quantum::Result<BoundRegion> {
	let mut program = QuantumRegionBuilder::new(1, 0)?;
	let q = program.qubit(0)?;
	program.gate(Gate::H, &[q], &[])?;
	program.gate(Gate::T, &[q], &[])?;
	program.finish()?.bind(&[])
}

#[gtest]
fn fusion_rejects_swapped_h_and_t_without_a_wire_edge() -> Result<()> {
	let source = hadamard_then_t()?;
	let swapped = source.instructions().iter().rev().cloned().collect();
	let result = VerifiedFusionOrder::verify(
		&source,
		&source
			.instructions()
			.iter()
			.rev()
			.map(Instruction::id)
			.collect::<Vec<_>>(),
		swapped,
		vec![],
		source.provenance_arc().clone(),
	);
	expect_true!(result.is_err());
	Ok(())
}

#[gtest]
fn exact_publication_rejects_swapped_h_and_t_without_a_wire_edge() -> Result<()> {
	let source = hadamard_then_t()?;
	let swapped = source.instructions().iter().rev().cloned().collect();
	let history = source.provenance_arc().clone();
	expect_true!(
		source
			.publish_exact_rewrite(swapped, vec![], history)
			.is_err()
	);
	Ok(())
}

#[gtest]
fn forward_output_edges_do_not_justify_reversing_noncommuting_factors() -> Result<()> {
	let source = hadamard_then_t()?;
	let [h, t] = source.instructions() else {
		return fail!("expected H and T");
	};
	let edges = vec![wire_edge(t.id(), h.id())];
	let result = VerifiedFusionOrder::verify(
		&source,
		&[t.id(), h.id()],
		vec![t.clone(), h.clone()],
		edges,
		source.provenance_arc().clone(),
	);
	expect_true!(result.is_err());
	Ok(())
}

#[gtest]
fn publication_rejects_wire_edges_beyond_the_region_limit() -> Result<()> {
	let mut builder = QuantumRegionBuilder::with_limits(
		1,
		0,
		ProgramLimits {
			max_dependencies: 1,
			..ProgramLimits::default()
		},
	)?;
	let q = builder.qubit(0)?;
	let before = builder.gate(Gate::H, &[q], &[])?;
	let after = builder.gate(Gate::X, &[q], &[])?;
	let source = builder.finish()?.bind(&[])?;
	let instructions = source.instructions().to_vec();
	let history = source.provenance_arc().clone();
	let mut edges = vec![wire_edge(before, after)];
	VerifiedFusionOrder::verify(
		&source,
		&source_order(&source),
		instructions.clone(),
		edges.clone(),
		history.clone(),
	)?;
	source
		.clone()
		.publish_exact_rewrite(instructions.clone(), edges.clone(), history.clone())?;
	edges.push(wire_edge(before, after));
	expect_true!(matches!(
		VerifiedFusionOrder::verify(
			&source,
			&source_order(&source),
			instructions.clone(),
			edges.clone(),
			history.clone()
		),
		Err(Error::Budget(_))
	));
	expect_true!(matches!(
		source.publish_exact_rewrite(instructions, edges, history),
		Err(Error::Budget(_))
	));
	Ok(())
}

#[gtest]
fn one_edge_per_wire_is_required_even_with_other_dependency_reasons() -> Result<()> {
	let mut builder = QuantumRegionBuilder::new(2, 1)?;
	let q = builder.qubit(0)?;
	let r = builder.qubit(1)?;
	let bit = builder.bit(0)?;
	let controls = [Control::new(q, ControlState::Zero)];
	let measure = builder.measure(q, bit)?;
	let a = builder.gate_if(bit, true, Gate::X, &[r], &controls)?;
	let b = builder.gate(Gate::H, &[r], &controls)?;
	builder.depend(a, b)?;
	let first = builder.reset(q)?;
	let second = builder.reset(q)?;
	let third = builder.measure(r, bit)?;
	let fourth = builder.measure(q, bit)?;
	builder.depend(third, fourth)?;
	let source = builder.finish()?.bind(&[])?;
	let history = source.provenance_arc().clone();
	let instructions = source.instructions().to_vec();
	let edges = source.dependencies();
	// Both complete proposals must publish before we remove one edge at a time.
	let order = VerifiedFusionOrder::verify(
		&source,
		&source_order(&source),
		instructions.clone(),
		edges.to_vec(),
		history.clone(),
	)?;
	let fused = source.clone().into_fused(order)?;
	let exact = source
		.clone()
		.publish_exact_rewrite(instructions.clone(), edges.to_vec(), history.clone())?
		.plan()?;
	verify_eq!(
		fused.stochastic_order(),
		vec![measure, first, second, third, fourth]
	)?;
	verify_eq!(
		exact.stochastic_order(),
		vec![measure, first, second, third, fourth]
	)?;
	verify_eq!(
		edges
			.iter()
			.filter(|e| e.kind == DependencyKind::Quantum)
			.count(),
		7
	)?;
	for (index, edge) in edges.iter().enumerate() {
		let mut incomplete = edges.to_vec();
		incomplete.remove(index);
		expect_true!(
			VerifiedFusionOrder::verify(
				&source,
				&source_order(&source),
				instructions.clone(),
				incomplete.clone(),
				history.clone()
			)
			.is_err(),
			"missing {edge:?}"
		);
		expect_true!(
			source
				.clone()
				.publish_exact_rewrite(instructions.clone(), incomplete, history.clone())
				.is_err(),
			"missing {edge:?}"
		);
	}
	Ok(())
}

#[gtest]
fn commuting_neighbors_cannot_hide_an_inverted_pair_that_changes_only_phase() -> Result<()> {
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	let q = builder.qubit(0)?;
	let x = builder.gate(Gate::X, &[q], &[])?;
	let id = builder.gate(Gate::Id, &[q], &[])?;
	let z = builder.gate(Gate::Z, &[q], &[])?;
	let source = builder.finish()?.bind(&[])?;
	let order = VerifiedFusionOrder::verify(
		&source,
		&[z, id, x],
		source.instructions().iter().rev().cloned().collect(),
		vec![wire_edge(z, id), wire_edge(id, x)],
		source.provenance_arc().clone(),
	);
	expect_true!(order.is_err());
	Ok(())
}

#[gtest]
fn changing_another_gates_control_is_a_noncommuting_hazard() -> Result<()> {
	let mut builder = QuantumRegionBuilder::new(2, 0)?;
	let q = builder.qubit(0)?;
	let r = builder.qubit(1)?;
	let x = builder.gate(Gate::X, &[q], &[])?;
	let controlled = builder.gate(Gate::X, &[r], &[Control::new(q, ControlState::Zero)])?;
	let source = builder.finish()?.bind(&[])?;
	let order = VerifiedFusionOrder::verify(
		&source,
		&[controlled, x],
		source.instructions().iter().rev().cloned().collect(),
		vec![wire_edge(controlled, x)],
		source.provenance_arc().clone(),
	);
	expect_true!(order.is_err());
	Ok(())
}

#[gtest]
fn an_empty_bound_region_cannot_adopt_an_unrelated_publication() -> Result<()> {
	let source = QuantumRegionBuilder::new(1, 0)?.finish()?.bind(&[])?;
	let foreign = hadamard_then_t()?;
	let instructions = foreign.instructions().to_vec();
	let edges = foreign.dependencies().to_vec();
	let history = foreign.provenance_arc().clone();
	expect_true!(matches!(
		VerifiedFusionOrder::verify(
			&source,
			&source_order(&source),
			instructions.clone(),
			edges.clone(),
			history.clone()
		),
		Err(Error::InvalidId)
	));
	expect_true!(matches!(
		source.publish_exact_rewrite(instructions, edges, history),
		Err(Error::InvalidId)
	));
	Ok(())
}

#[gtest]
fn rebuilding_a_program_cannot_expand_the_owners_identifier_ranges() -> Result<()> {
	let source = QuantumRegionBuilder::new(1, 1)?.finish()?;
	for (qubits, bits, parameters) in [
		(2, 1, vec![]),
		(1, 2, vec![]),
		(1, 1, vec!["extra".to_owned()]),
	] {
		let enlarged = QuantumRegion::from_parts(
			source.owner(),
			qubits,
			bits,
			parameters,
			vec![],
			vec![],
			source.limits(),
			source.provenance_arc().clone(),
		);
		expect_true!(matches!(enlarged, Err(Error::InvalidId)));
	}
	Ok(())
}

#[gtest]
fn sampling_order_cannot_replace_physical_dependencies() -> Result<()> {
	for measure in [true, false] {
		let mut builder = QuantumRegionBuilder::new(2, 2)?;
		let (q, r) = (builder.qubit(0)?, builder.qubit(1)?);
		let (before, after) = if measure {
			(
				builder.measure(q, builder.bit(0)?)?,
				builder.measure(r, builder.bit(1)?)?,
			)
		} else {
			(
				builder.gate(Gate::T, &[q], &[])?,
				builder.gate(Gate::T, &[r], &[])?,
			)
		};
		builder.depend(before, after)?;
		let source = builder.finish()?.bind(&[])?;
		verify_eq!(source.dependency_depth(), 2)?;
		let edges = vec![DependencyEdge {
			before,
			after,
			kind: DependencyKind::Stochastic,
		}];
		let history = source.provenance_arc().clone();
		let instructions = source.instructions().to_vec();
		expect_true!(
			VerifiedFusionOrder::verify(
				&source,
				&source_order(&source),
				instructions.clone(),
				edges.clone(),
				history.clone()
			)
			.is_err()
		);
		expect_true!(
			source
				.publish_exact_rewrite(instructions, edges, history)
				.is_err()
		);
	}
	Ok(())
}

#[gtest]
fn fusion_rejects_exchanged_payloads_under_unchanged_occurrence_ids() -> Result<()> {
	let source = hadamard_then_t()?;
	let mut instructions = source.instructions().to_vec();
	let [h, t] = instructions.as_mut_slice() else {
		return fail!("expected H and T");
	};
	std::mem::swap(&mut h.operation, &mut t.operation);
	expect_true!(
		VerifiedFusionOrder::verify(
			&source,
			&source_order(&source),
			instructions,
			source.dependencies().to_vec(),
			source.provenance_arc().clone()
		)
		.is_err()
	);
	Ok(())
}
