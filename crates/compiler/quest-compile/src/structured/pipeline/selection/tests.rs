use crate::structured::terminal::tests::options;
use crate::{
	BudgetLedger, OptimizerSnapshot, PassClaim, PortableProvenance, TerminalStatus,
	structured::source::{Invocation, Template},
};
use googletest::prelude::*;
use quest_language::{
	SourceId, SourceMap, SourceSnapshot,
	ssa::{Captures, InstructionKind as K},
	syntax,
};

fn compile(text: &str) -> Result<Invocation> {
	let source = SourceSnapshot::new(SourceId::new(1), "selection.qasm", text);
	let tokens = syntax::lex(&source, syntax::ParseLimits::default())?;
	let template = Template::load(&tokens, SourceMap::try_from(vec![source])?, vec![])?;
	Ok(template.bind(&Captures::default(), &[])?)
}

fn path(source: &Invocation) -> PortableProvenance {
	PortableProvenance::unchanged(OptimizerSnapshot::Structured(source.verified().snapshot()))
}

#[gtest]
fn signed_product_keeps_the_current_operand_order_and_both_qubit_results() -> Result<()> {
	let input = compile("qubit[3] q; negctrl @ x q[2],q[0]; negctrl @ z q[2],q[0];")?;
	let opts = options(3)?;
	let ledger = BudgetLedger::new(opts.limits());
	let owner = input.verified();
	let block = owner.program().blocks.first().or_fail()?;
	let calls = block
		.instructions
		.iter()
		.enumerate()
		.filter(|(_, op)| matches!(op.kind, K::Gate { .. }))
		.collect::<Vec<_>>();
	let slot = owner.program().slots.first().or_fail()?.id;
	let trial = input
		.publication(&path(&input))?
		.select_target(&opts, &ledger)?;
	let winner = trial.commit();
	verify_eq!(winner.status(), TerminalStatus::Complete)?;
	verify_eq!(
		winner.claim().input(),
		OptimizerSnapshot::Structured(owner.snapshot())
	)?;
	verify_eq!(
		winner.claim().output(),
		OptimizerSnapshot::Target(winner.id())
	)?;
	verify_eq!(winner.claim().kind(), PassClaim::NumericalRounding)?;
	let [window] = winner.windows() else {
		return fail!("expected one selected fusion");
	};
	verify_eq!(
		window
			.inputs()
			.iter()
			.map(|i| (i.block, i.instruction, i.span))
			.collect::<Vec<_>>(),
		calls
			.iter()
			.map(|(index, op)| (block.id, *index, op.span))
			.collect::<Vec<_>>()
	)?;
	verify_eq!(window.interface(), &[(slot, 2), (slot, 0)])?;
	verify_eq!(
		window.outputs(),
		&calls
			.last()
			.or_fail()?
			.1
			.linear_definitions()
			.collect::<Vec<_>>()
	)?;
	let ops = window.operations().collect::<Vec<_>>();
	let [
		crate::Operation::Numerical {
			matrix,
			controls,
			targets,
		},
	] = ops.as_slice()
	else {
		return fail!("expected one product");
	};
	verify_eq!(targets.first().or_fail()?.index(), 1)?;
	verify_eq!(controls.first().or_fail()?.qubit().index(), 0)?;
	verify_eq!(
		controls.first().or_fail()?.state(),
		crate::ControlState::Zero
	)?;
	for (row, column, value) in [(0, 0, 0.), (1, 0, -1.), (0, 1, 1.), (1, 1, 0.)] {
		verify_eq!(
			matrix.view()[(row, column)],
			num_complex::Complex64::new(value, 0.)
		)?;
	}
	drop(winner);
	verify_eq!(ledger.usage().retained_bytes, 0)
}

#[gtest]
fn a_partial_selection_emits_the_whole_window_once_and_rejects_a_stale_site() -> Result<()> {
	let text = "qubit[3] q; negctrl @ x q[2],q[0]; negctrl @ z q[2],q[0]; x q[1];";
	let input = compile(text)?;
	let opts = options(3)?.with_terminal(crate::TerminalOptions::new(64, 2, 2, 1024, 1 << 20)?);
	let ledger = BudgetLedger::new(opts.limits());
	let target = input
		.publication(&path(&input))?
		.select_target(&opts, &ledger)?
		.commit();
	let [window] = target.windows() else {
		return fail!("expected one partial selection");
	};
	verify_eq!(window.operations().len(), 2)?;
	let owner = input.verified();
	let block = owner.program().blocks.first().or_fail()?;
	let handle = owner.block_handle(block.id).or_fail()?;
	let mut results = Vec::new();
	let mut seen = Vec::new();
	for (index, op) in block.instructions.iter().enumerate() {
		let site = target.site(handle, index)?;
		if matches!(op.kind, K::Gate { .. }) {
			let site = site.or_fail()?;
			seen.push((
				site.ordinal,
				site.operands.to_vec(),
				site.emission.map(|window| window.operations().len()),
			));
			results.extend(op.linear_definitions());
		} else {
			verify_true!(site.is_none())?;
		}
	}
	verify_eq!(
		seen,
		[
			(0, vec![0, 1], None),
			(0, vec![0, 1], None),
			(0, vec![2], Some(2))
		]
	)?;
	verify_eq!(window.outputs(), results.get(2..).or_fail()?)?;
	let rebound = compile(text)?;
	let other = rebound.verified();
	let stale = other
		.block_handle(other.program().blocks.first().or_fail()?.id)
		.or_fail()?;
	verify_true!(target.site(stale, 0).is_err())
}

#[gtest]
fn exact_cleanup_competes_against_the_physical_baseline_and_keeps_its_own_claim() -> Result<()> {
	use crate::TargetSkippedStage::StaticCostComparison;
	for (text, accept) in [
		(
			"qubit[2] q; h q[1]; h q[1]; barrier q; x q[0]; z q[0]; reset q[1];",
			true,
		),
		("qubit[2] q; input int i; h q[0]; h q[0]; x q[i];", false),
	] {
		let input = compile(text)?;
		let opts = options(2)?;
		let ledger = BudgetLedger::new(opts.limits());
		let initial = OptimizerSnapshot::Structured(input.verified().snapshot());
		let trial = input
			.publication(&path(&input))?
			.select_target(&opts, &ledger)?;
		let overlap = ledger.usage().retained_bytes;
		let target: crate::structured::CheckedTarget = trial.commit();
		if accept {
			verify_lt!(ledger.usage().retained_bytes, overlap)?;
		} else {
			verify_eq!(ledger.usage().retained_bytes, overlap)?;
		}
		verify_eq!(target.status(), TerminalStatus::Complete)?;
		verify_eq!(target.claim().input(), initial)?;
		verify_eq!(
			target.claim().output(),
			OptimizerSnapshot::Target(target.id())
		)?;
		verify_eq!(target.claim().kind(), PassClaim::NumericalRounding)?;
		verify_eq!(target.windows().len(), 1)?;
		let selected = OptimizerSnapshot::Structured(target.execution().verified().snapshot());
		if accept {
			let exact = target.exact_report().or_fail()?;
			verify_eq!(exact.inverse_pairs, 1)?;
			verify_eq!(exact.claim().input(), initial)?;
			verify_eq!(exact.claim().output(), selected)?;
			verify_ne!(selected, initial)?;
		} else {
			verify_true!(target.exact_report().is_none())?;
			verify_eq!(selected, initial)?;
			verify_true!(target.skipped_stages().contains(&StaticCostComparison))?;
		}
		drop(target);
		verify_eq!(ledger.usage().retained_bytes, 0)?;
	}
	Ok(())
}

#[gtest]
fn exact_limits_and_dispatch_rollback_keep_the_admitted_source_reusable() -> Result<()> {
	use crate::{OptimizationLimits, TargetSkippedStage};
	let input = compile("qubit q; h q; h q; barrier q; x q; z q;")?;
	let path = path(&input);
	let initial = path.claim().output();
	let run = |limits| -> Result<_> {
		let opts = options(1)?.with_limits(limits);
		let ledger = BudgetLedger::new(limits);
		let trial = input.publication(&path)?.select_target(&opts, &ledger)?;
		let usage = ledger.usage();
		let status = trial.selected().status();
		let id = trial.selected().id();
		if status == TerminalStatus::Complete {
			verify_eq!(trial.selected().windows().len(), 1)?;
			verify_true!(trial.selected().exact_report().is_some())?;
		}
		let restored = trial.rollback(TerminalStatus::StorageLimit)?;
		verify_eq!(restored.status(), TerminalStatus::StorageLimit)?;
		verify_ne!(restored.id(), id)?;
		verify_eq!(restored.claim().kind(), PassClaim::Unchanged)?;
		verify_eq!(restored.claim().input(), initial)?;
		verify_eq!(
			restored.claim().output(),
			OptimizerSnapshot::Target(restored.id())
		)?;
		verify_eq!(
			restored.execution().verified().snapshot(),
			input.verified().snapshot()
		)?;
		verify_true!(restored.windows().is_empty())?;
		verify_true!(restored.exact_report().is_none())?;
		verify_eq!(
			restored.skipped_stages(),
			&[TargetSkippedStage::WorkerSearch]
		)?;
		if status == TerminalStatus::Complete {
			verify_lt!(ledger.usage().retained_bytes, usage.retained_bytes)?;
		}
		drop(restored);
		verify_eq!(ledger.usage().retained_bytes, 0)?;
		verify_eq!(ledger.usage().work, usage.work)?;
		Ok((status, usage))
	};
	let (status, usage) = run(OptimizationLimits::default())?;
	verify_eq!(status, TerminalStatus::Complete)?;
	verify_eq!(
		run(OptimizationLimits::new(usage.work, usage.peak_bytes)?)?,
		(status, usage)
	)?;
	verify_eq!(
		run(OptimizationLimits::new(
			usage.work.saturating_sub(1),
			usage.peak_bytes
		)?)?
		.0,
		TerminalStatus::WorkLimit
	)?;
	verify_eq!(
		run(OptimizationLimits::new(
			usage.work,
			usage.peak_bytes.saturating_sub(1)
		)?)?
		.0,
		TerminalStatus::StorageLimit
	)?;
	Ok(())
}

#[gtest]
fn target_limits_precede_cleanup_and_deployment_controls_which_passes_can_run() -> Result<()> {
	use crate::{
		CostProfile, DeploymentKind, DeploymentSnapshot, OptimizationTarget, TargetOptions,
		TargetSkippedStage,
	};
	let source = compile("qubit q; h q; h q; barrier q; x q; z q;")?;
	let path = path(&source);
	let publication = source.publication(&path)?;
	let options = options(1)?;
	let ledger = BudgetLedger::new(options.limits());
	let wrong = crate::structured::terminal::tests::options(2)?;
	verify_true!(publication.select_target(&wrong, &ledger).is_err())?;
	let global = options
		.clone()
		.with_approximation(crate::ApproximationMode::global(
			crate::RBig::from_parts_signed(1.into(), 100.into()),
		)?);
	verify_true!(publication.select_target(&global, &ledger).is_err())?;
	verify_eq!(ledger.usage().work, 0)?;
	for distributed in [false, true] {
		let deployment = DeploymentSnapshot::new(
			DeploymentKind::StateVector,
			1,
			false,
			distributed,
			false,
			0,
			if distributed { 2 } else { 1 },
			if distributed { 1 } else { 2 },
		)?;
		let opts = TargetOptions::default_for(OptimizationTarget::once(
			deployment,
			CostProfile::CliffordTV2,
		)?);
		let selected = publication.select_target(&opts, &ledger)?.commit();
		verify_eq!(selected.deployment(), deployment)?;
		verify_true!(selected.windows().is_empty())?;
		verify_eq!(selected.fusion_status(), None)?;
		verify_eq!(selected.exact_report().is_none(), distributed)?;
		verify_eq!(
			selected
				.skipped_stages()
				.contains(&TargetSkippedStage::UnknownCommunication),
			distributed
		)?;
	}
	for (limit, expected) in [
		(383, crate::FusionStatus::MatrixBytes),
		(384, crate::FusionStatus::Complete),
	] {
		let opts =
			options
				.clone()
				.with_terminal(crate::TerminalOptions::new(64, 1, 32, limit, 1 << 20)?);
		let selected = publication.select_target(&opts, &ledger)?.commit();
		verify_eq!(selected.fusion_status(), Some(expected))?;
		verify_eq!(selected.windows().len(), usize::from(limit == 384))?;
	}
	verify_eq!(ledger.usage().retained_bytes, 0)
}

#[gtest]
fn an_unchanged_call_site_cannot_hide_an_unscored_callee_edit() -> Result<()> {
	let input =
		compile("gate pair a { h a; h a; } input bool f; qubit q; if(f){x q; x q;}else{pair q;}")?;
	let opts = options(1)?;
	let ledger = BudgetLedger::new(opts.limits());
	let target = input
		.publication(&path(&input))?
		.select_target(&opts, &ledger)?
		.commit();
	verify_eq!(target.status(), TerminalStatus::Complete)?;
	verify_true!(target.exact_report().is_none())?;
	verify_true!(
		target
			.skipped_stages()
			.contains(&crate::TargetSkippedStage::StaticCostComparison)
	)?;
	verify_eq!(
		target.execution().verified().snapshot(),
		input.verified().snapshot()
	)?;
	verify_eq!(target.windows().len(), 1)?;
	let structural = crate::TargetOptions::default_for(crate::OptimizationTarget::once(
		opts.target().deployment(),
		crate::CostProfile::CliffordTV2,
	)?);
	let changed = input
		.publication(&path(&input))?
		.select_target(&structural, &ledger)?
		.commit();
	verify_true!(changed.exact_report().is_none())?;
	verify_true!(
		changed
			.skipped_stages()
			.contains(&crate::TargetSkippedStage::StaticCostComparison)
	)?;
	let input = compile("input bool f; qubit q; if(f){x q; x q;}else{z q;}")?;
	let target = input
		.publication(&path(&input))?
		.select_target(&opts, &ledger)?
		.commit();
	verify_eq!(target.exact_report().or_fail()?.inverse_pairs, 1)?;
	verify_eq!(target.claim().kind(), PassClaim::ExactAlgebra)?;
	verify_true!(target.windows().is_empty())?;
	// A prior portable edit survives a failed target trial.
	let (edited, report) = input.optimize_quantum(crate::StructuredQuantumOptions::default())?;
	let mut prior = path(&input);
	prior.advance(
		crate::PortableScopedClaim::from_scoped(*report.claim())?,
		None,
	)?;
	let trial = edited.publication(&prior)?.select_target(&opts, &ledger)?;
	verify_true!(trial.selected().exact_report().is_none())?;
	let restored = trial.rollback(TerminalStatus::WorkLimit)?;
	verify_eq!(
		restored.execution().verified().snapshot(),
		edited.verified().snapshot()
	)?;
	verify_eq!(restored.claim().input(), prior.claim().input())?;
	verify_eq!(restored.claim().kind(), PassClaim::ExactAlgebra)
}

#[gtest]
fn partial_products_preserve_the_full_phase_and_price_each_emission_once() -> Result<()> {
	use proptest::test_runner::{Config, RngAlgorithm, TestCaseError, TestRng, TestRunner};
	use quest_language::classical::{FloatWidth, ScalarValue};
	let input = compile(
		"qubit[3] q; gphase(0.375); negctrl @ cx q[2],q[0],q[1]; negctrl @ cz q[2],q[0],q[1]; negctrl @ x q[1],q[0]; negctrl @ z q[1],q[0]; x q[2];",
	)?;
	// A dispatch-heavy target makes both signed pairs worth fusing, including
	// the pair with two controls that needs the larger dense representation.
	let weights = crate::NativeWeights {
		dispatch: std::num::NonZeroU32::new(32).or_fail()?,
		..Default::default()
	};
	let target = crate::OptimizationTarget::once(
		options(3)?.target().deployment(),
		crate::CostProfile::NativeV2(weights),
	)?;
	let opts = crate::TargetOptions::default_for(target)
		.with_terminal(crate::TerminalOptions::new(64, 3, 2, 1 << 20, 1 << 20)?);
	let check = |(angle, adjoint, positive): (f64, bool, bool)| -> Result<()> {
		let (source, ()) = input.transform(|owner| -> Result<_> {
			let mut raw = owner.program().clone();
			for op in raw
				.blocks
				.iter_mut()
				.flat_map(|block| &mut block.instructions)
			{
				match &mut op.kind {
					K::Constant(v)
						if v.to_f64().map(f64::to_bits).ok() == Some(0.375f64.to_bits()) =>
					{
						*v = ScalarValue::floating(FloatWidth::F64, angle)?;
					}
					K::Gate {
						gate: quest_language::GateKind::GlobalPhase,
						modifiers,
						..
					} => modifiers.adjoint = adjoint,
					K::Gate { modifiers, .. } if positive => {
						modifiers.controls.fill(crate::ControlState::One);
					}
					_ => (),
				}
			}
			Ok((
				raw.verify_with_captures(
					owner.captures().clone(),
					quest_language::semantic::CompileLimits::default(),
				)?,
				(),
			))
		})?;
		let ledger = BudgetLedger::new(opts.limits());
		let selected = source
			.publication(&path(&source))?
			.select_target(&opts, &ledger)?
			.commit();
		let [window] = selected.windows() else {
			return fail!("expected both products in one selected window");
		};
		verify_eq!(window.inputs().len(), 6)?;
		verify_eq!(window.operations().len(), 4)?;
		let block = window.inputs().first().or_fail()?.block;
		let owner = selected.execution().verified();
		let cost = selected
			.forecast(owner.block_handle(block).or_fail()?, opts.target(), &ledger)?
			.or_fail()?
			.native()
			.or_fail()?;
		// One phase, two dense pairs (8 and 4 rows with controls embedded), one X.
		verify_eq!(cost.dispatches(), 4)?;
		verify_eq!(cost.payload_bytes(), 2560)?;
		check_columns(window, if adjoint { -angle } else { angle }, positive)?;
		drop(selected);
		verify_eq!(ledger.usage().retained_bytes, 0)
	};
	check((-0.0, true, false))?;
	check((0.375, false, false))?;
	let mut runner = TestRunner::new_with_rng(
		Config {
			cases: 24,
			failure_persistence: None,
			..Default::default()
		},
		TestRng::deterministic_rng(RngAlgorithm::ChaCha),
	);
	runner.run(
		&(-3.0..3.0, proptest::bool::ANY, proptest::bool::ANY),
		|args| check(args).map_err(|e| TestCaseError::fail(e.to_string())),
	)?;
	Ok(())
}

#[expect(
	clippy::arithmetic_side_effects,
	reason = "Three-bit basis indices and unit-magnitude complex amplitudes"
)]
fn check_columns(window: &super::Window, phase: f64, positive: bool) -> Result<()> {
	use crate::{ControlState, Operation};
	use num_complex::Complex64 as C;
	for column in 0usize..8 {
		let mut row = column;
		let mut expected = C::from_polar(1., phase);
		// X then Z on bit 1 under the signed outer control and positive bit 0,
		// then on bit 0 under the signed bit 1.
		if row & 1 != 0 && (row & 4 != 0) == positive {
			row ^= 2;
			if row & 2 != 0 {
				expected = -expected;
			}
		}
		if (row & 2 != 0) == positive {
			row ^= 1;
			if row & 1 != 0 {
				expected = -expected;
			}
		}
		row ^= 4;
		let mut amplitudes = [C::ZERO; 8];
		*amplitudes.get_mut(column).or_fail()? = C::ONE;
		let bit = |id: crate::QubitId| -> Result<usize> {
			Ok(1usize << window.interface().get(id.index()).or_fail()?.1)
		};
		for op in window.operations() {
			let prev = amplitudes;
			for (index, out) in amplitudes.iter_mut().enumerate() {
				let mut active = true;
				for c in op.operands().controls() {
					active &= (index & bit(c.qubit())? != 0) == (c.state() == ControlState::One);
				}
				if !active {
					continue;
				}
				if let Operation::GlobalPhase { radians, .. } = op {
					*out *= C::from_polar(1., *radians);
					continue;
				}
				let [target] = op.operands().targets() else {
					return fail!("expected a single target");
				};
				let mask = bit(*target)?;
				*out = match op {
					Operation::Gate {
						gate: crate::BoundGate::X,
						..
					} => *prev.get(index ^ mask).or_fail()?,
					Operation::Numerical { matrix, .. } => {
						verify_true!(matrix.unitary_evidence().is_none())?;
						let r = usize::from(index & mask != 0);
						matrix.view()[(r, 0)] * prev.get(index & !mask).or_fail()?
							+ matrix.view()[(r, 1)] * prev.get(index | mask).or_fail()?
					}
					_ => return fail!("unexpected singleton"),
				};
			}
		}
		// Every product is a signed permutation. Only the single phase uses trigonometry.
		for (i, value) in amplitudes.iter().enumerate() {
			let wanted = if i == row { expected } else { C::ZERO };
			verify_le!((*value - wanted).norm(), 4. * f64::EPSILON)?;
		}
	}
	Ok(())
}

#[gtest]
#[expect(
	clippy::arithmetic_side_effects,
	reason = "Bounded difference of two unit-magnitude complex numbers"
)]
fn a_bound_rotation_coexists_with_shared_numerical_payloads() -> Result<()> {
	use crate::{Angle, BoundGate, Gate, MatrixPolicy, ProgramBuilder, QuantumRegionBuilder};
	for channel in [false, true] {
		let mut builder = QuantumRegionBuilder::new(1, 0)?;
		let q = builder.qubit(0)?;
		let matrix = BoundGate::X.matrix(MatrixPolicy::default())?;
		for _ in 0..2 {
			if channel {
				builder.channel(vec![matrix.clone()], &[q], 1e-12)?;
			} else {
				builder.numerical(matrix.clone(), &[q], &[])?;
			}
		}
		let angle = 0.6875;
		builder.gate(Gate::Rz(Angle::radians(angle)?), &[q], &[])?;
		builder.gate(Gate::X, &[q], &[])?;
		let (input, origin) = ProgramBuilder::checked_region(builder.finish()?.bind(&[])?)?;
		let path = path(&input);
		let publication = input.publication(&path)?.whole(&origin)?;
		let opts = options(1)?;
		let ledger = BudgetLedger::new(opts.limits());
		let trial = publication.select_target(&opts, &ledger);
		if channel {
			verify_true!(trial.is_err())?;
			verify_eq!(ledger.usage().work, 0)?;
			continue;
		}
		let target = trial?.commit();
		let [window] = target.windows() else {
			return fail!("expected a bound rotation product");
		};
		let Some(crate::Operation::Numerical { matrix, .. }) = window.operations().next() else {
			return fail!("expected X Rz");
		};
		// Two analytic entries, each obtained with one sin_cos and exact sign changes.
		for (i, j, theta) in [(0, 1, angle * 0.5), (1, 0, angle * (-0.5))] {
			verify_le!(
				(matrix.view()[(i, j)] - num_complex::Complex64::from_polar(1., theta)).norm(),
				4. * f64::EPSILON
			)?;
		}
		let block = window.inputs().first().or_fail()?.block;
		let handle = target
			.execution()
			.verified()
			.block_handle(block)
			.or_fail()?;
		let cost = target
			.forecast(handle, opts.target(), &ledger)?
			.or_fail()?
			.native()
			.or_fail()?;
		// One pair for the two uses of the same captured allocation, one for the product.
		verify_eq!(cost.dispatches(), 3)?;
		verify_eq!(cost.payload_bytes(), 256)?;
		drop(target);
		verify_eq!(ledger.usage().retained_bytes, 0)?;
	}
	Ok(())
}

#[gtest]
fn only_static_scalar_cfg_gates_are_eligible() -> Result<()> {
	for (text, width, count) in [
		("gate pair a { h a; x a; } qubit q; inv @ pair q;", 1, 0),
		("def pair(qubit a) { h a; x a; } qubit q; pair(q);", 1, 1),
		("qubit[2] q; input int i; h q[i]; x q[i];", 2, 0),
		("qubit[2] q; h q; x q;", 2, 0),
		("qubit q; pow(2) @ h q; x q;", 1, 0),
		("qubit q; h q; barrier q; x q;", 1, 0),
	] {
		let input = compile(text)?;
		let opts = options(width)?;
		let ledger = BudgetLedger::new(opts.limits());
		let selected = input
			.publication(&path(&input))?
			.select_target(&opts, &ledger)?
			.commit();
		verify_eq!(selected.windows().len(), count).with_failure_message(|| text.to_owned())?;
		verify_eq!(
			selected.claim().kind(),
			if count == 0 {
				PassClaim::Unchanged
			} else {
				PassClaim::NumericalRounding
			}
		)?;
		if count == 0 {
			verify_true!(selected.fusion_status().is_none())?;
		}
	}
	Ok(())
}

#[gtest]
fn an_open_checked_group_blocks_an_unrelated_window_and_invalidates_the_old_claim() -> Result<()> {
	let input = compile("qubit[2] q; qubit a; input int i; x q[i]; h a; x a;")?;
	let opts = options(3)?;
	let ledger = BudgetLedger::new(opts.limits());
	let (open, ()) = input.transform(|owner| -> Result<_> {
		let mut raw = owner.program().clone();
		let ops = &mut raw.blocks.first_mut().or_fail()?.instructions;
		let first = ops
			.iter()
			.position(|op| matches!(op.kind, K::Gate { .. }))
			.or_fail()?;
		let last = ops
			.iter()
			.rposition(|op| matches!(op.kind, K::Gate { .. }))
			.or_fail()?;
		// Delay the dynamic use and its PutHeld until both independent gates finish.
		ops.get_mut(first..=last).or_fail()?.rotate_left(2);
		Ok((
			raw.verify_with_captures(
				owner.captures().clone(),
				quest_language::semantic::CompileLimits::default(),
			)?,
			(),
		))
	})?;
	verify_true!(open.publication(&path(&input)).is_err())?;
	for (source, count) in [(&input, 1), (&open, 0)] {
		let trial = source
			.publication(&path(source))?
			.select_target(&opts, &ledger)?;
		verify_eq!(trial.selected().windows().len(), count)?;
		verify_eq!(trial.selected().status(), TerminalStatus::Complete)?;
	}
	verify_eq!(ledger.usage().retained_bytes, 0)
}

#[gtest]
fn forecasts_distinguish_changed_selections_and_measurement_wires() -> Result<()> {
	use super::{BlockCompare, compare_selected};
	let input = compile("qubit[2] q; h q[1]; x q[1]; bit b=measure q[1]; reset q;")?;
	let opts = options(2)?;
	let ledger = BudgetLedger::new(opts.limits());
	let capped = opts
		.clone()
		.with_terminal(crate::TerminalOptions::new(64, 1, 32, 383, 1 << 20)?);
	let publication = input
		.publication(&path(&input))?
		.select_target(&opts, &ledger)?
		.commit();
	let baseline = input
		.publication(&path(&input))?
		.select_target(&capped, &ledger)?
		.commit();
	verify_eq!(publication.windows().len(), 1)?;
	verify_true!(baseline.windows().is_empty())?;
	verify_eq!(
		publication.execution().verified().snapshot(),
		baseline.execution().verified().snapshot()
	)?;
	// Supply checked selections to the same pairwise forecast used by the optimizer.
	verify_eq!(
		compare_selected(&publication.chosen, &baseline.chosen, &opts, &ledger)?,
		BlockCompare::Cost(crate::CostComparison::Better)
	)?;
	verify_eq!(
		compare_selected(&baseline.chosen, &publication.chosen, &opts, &ledger)?,
		BlockCompare::Cost(crate::CostComparison::Worse)
	)?;
	let (different, ()) = input.transform(|owner| -> Result<_> {
		let mut raw = owner.program().clone();
		// Change just the wire measured after the selected pair.
		let take = raw
			.blocks
			.first_mut()
			.or_fail()?
			.instructions
			.iter_mut()
			.rev()
			.find(|op| matches!(op.kind, K::Take { .. }))
			.or_fail()?;
		let K::Take { indices } = &mut take.kind else {
			return Err(crate::Error::InvalidId.into());
		};
		let quest_language::ssa::LinearType::Register { out, .. } =
			&mut take.linear_results.first_mut().or_fail()?.ty
		else {
			return Err(crate::Error::InvalidId.into());
		};
		*indices.first_mut().or_fail()? = 0;
		*out.first_mut().or_fail()? = 0;
		Ok((
			raw.verify_with_captures(
				owner.captures().clone(),
				quest_language::semantic::CompileLimits::default(),
			)?,
			(),
		))
	})?;
	let changed = different
		.publication(&path(&different))?
		.select_target(&opts, &ledger)?
		.commit();
	verify_eq!(
		compare_selected(&changed.chosen, &baseline.chosen, &opts, &ledger)?,
		BlockCompare::EffectSequenceChanged
	)
}

#[gtest]
fn a_failed_second_trial_keeps_the_previous_checked_product() -> Result<()> {
	let input = compile("qubit q; h q; x q; reset q; x q; z q;")?;
	let opts = options(1)?;
	let ledger = BudgetLedger::new(opts.limits());
	let path = path(&input);
	let publication = input.publication(&path)?;
	let both = publication.select_target(&opts, &ledger)?.commit();
	verify_eq!(both.windows().len(), 2)?;
	verify_eq!(both.status(), TerminalStatus::Complete)?;
	let used = ledger.usage();
	let limits =
		crate::OptimizationLimits::new(used.work.checked_sub(1).or_fail()?, used.peak_bytes)?;
	let short = BudgetLedger::new(limits);
	let partial = publication
		.select_target(&opts.with_limits(limits), &short)?
		.commit();
	verify_eq!(partial.status(), TerminalStatus::WorkLimit)?;
	let [first] = partial.windows() else {
		return fail!("the first product was independently admitted");
	};
	verify_eq!(first.outputs(), both.windows().first().or_fail()?.outputs())?;
	verify_eq!(
		first.inputs().first().or_fail()?.instruction,
		both.windows()
			.first()
			.or_fail()?
			.inputs()
			.first()
			.or_fail()?
			.instruction
	)?;
	verify_eq!(partial.claim().kind(), PassClaim::NumericalRounding)?;
	verify_lt!(short.usage().retained_bytes, used.retained_bytes)?;
	drop(partial);
	verify_eq!(short.usage().retained_bytes, 0)
}
