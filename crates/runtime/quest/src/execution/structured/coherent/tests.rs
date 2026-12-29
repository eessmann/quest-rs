mod routines;

use super::Storage::Standalone;
use crate::{Complex64, Environment, QubitCount};
use googletest::prelude::*;
use quest_compile::{
	__macro_support::invoke,
	language::vm::{InterpreterLimits, direct::prepared::prepare_dispatch},
};

#[gtest]
fn frozen_results_and_signed_gates_survive_reuse() -> Result<()> {
	let source = invoke! {
		qubit[2] q;
		negctrl @ x q[0],q[1];
		output int answer = 6 * 7;
		output array[float[64],1,2] weights = {{-0.0,0.5}};
	}?;
	let dispatch = prepare_dispatch(
		source.verified().runnable().or_fail()?,
		InterpreterLimits::default(),
	)?;
	let env = Environment::builder().build()?;
	let resources = &env.resources;
	let mut state = env.state_vector(QubitCount::new(2)?)?;
	let inputs = resources.preparation_inputs()?;
	let admitted = resources.close_coherent(
		source,
		&dispatch,
		&inputs,
		Standalone(state.deployment().compiler_snapshot()?),
		None,
		|_| Ok(()),
	)?;
	verify_eq!(
		admitted.output().outputs["answer"]
			.as_scalar()
			.or_fail()?
			.to_i128()?,
		42
	)?;
	let frozen = admitted.output().clone();
	let mut owner = admitted.materialize()?;
	let live = env.allocated_bytes();
	let output = dispatch.output_storage().or_fail()?;
	let seed = [43, 71];
	quest_sys::set_qu_est_seeds(&seed)?;
	// Cancelling the pending run must release the entire copy before
	// commitment, leaving the register and the random stream untouched.
	state.init_zero()?;
	let mut pending = None;
	let heap = allocation_counter::measure(|| pending = Some(owner.admit_run(&mut state)));
	let run = pending.or_fail()??;
	verify_gt!(heap.bytes_current, 0)?;
	verify_le!(usize::try_from(heap.bytes_max)?, output)?;
	verify_eq!(env.allocated_bytes().checked_sub(live), Some(output))?;
	drop(run);
	verify_eq!(env.allocated_bytes(), live)?;
	verify_eq!(state.amplitude(0)?, Complex64::ONE)?;
	let mut samples = || -> Result<Vec<_>> {
		(0..32)
			.map(|_| {
				state.init_zero()?;
				state.h(0)?;
				Ok(state.measure(0)?)
			})
			.collect()
	};
	let continuation = samples()?;
	quest_sys::set_qu_est_seeds(&seed)?;
	verify_eq!(samples()?, continuation)?;
	for column in 0..4 {
		let mut basis = [Complex64::ZERO; 4];
		basis[column] = Complex64::ONE;
		state.init_pure(&basis)?;
		let run = owner.admit_run(&mut state)?;
		let mut result = run.execute()?;
		verify_eq!(
			result.outputs["answer"].as_scalar().or_fail()?.to_i128()?,
			42
		)?;
		verify_eq!(result, frozen)?;
		verify_eq!(result.allocated_qubits, 2)?;
		verify_eq!(
			(result.completed_measurements, result.completed_resets),
			(0, 0)
		)?;
		let [row] = result.outputs["weights"].as_array().or_fail()? else {
			return fail!("expected one row");
		};
		let values = row.as_array().or_fail()?;
		verify_eq!(values.len(), 2)?;
		for (value, expected) in values.iter().zip([-0_f64, 0.5]) {
			verify_eq!(
				value.as_scalar().or_fail()?.to_f64()?.to_bits(),
				expected.to_bits()
			)?;
		}
		result.outputs.clear();
		verify_eq!(env.allocated_bytes(), live)?;
		let dest = if column & 1 == 0 { column ^ 2 } else { column };
		for row in 0..4 {
			verify_eq!(
				state.amplitude(row)?,
				Complex64::from(f64::from(row == dest))
			)?;
		}
	}
	Ok(())
}

#[gtest]
fn resolved_zero_omits_native_actions_but_later_positive_visits_keep_their_ids() -> Result<()> {
	use crate::execution::profiles::tests::{complex_flip, matrix_routine};
	let flip = matrix_routine(complex_flip()?)?;
	let source = invoke! {
		routine dormant[1] = ${flip};
		gate silent a { h a; }
		gate live a { z a; }
		def pulse(qubit a, int n) { pow(n) @ live a; }
		qubit[2] q;
		uint[64] zero=0;
		pow(zero) @ silent q;
		pow(zero) @ dormant q;
		pulse(q[0],0); pulse(q[1],1); pulse(q[0],0);
	}?;
	let dispatch = prepare_dispatch(
		source.verified().runnable().or_fail()?,
		InterpreterLimits::default(),
	)?;
	let env = Environment::builder().build()?;
	let mut library = crate::preparation::GateRecipeLibrary::default();
	// At the narrowest partition the dormant dense matrix and H
	// would both fail. Only the active Z reaches partition checks.
	let partitioned = env.resources.close_coherent(
		source.clone(),
		&dispatch,
		&env.resources.preparation_inputs()?,
		Standalone(deployment(2, 0, 4)?),
		None,
		|_| Ok(()),
	)?;
	verify_eq!(partitioned.preparation_report().matrix_pairs, 0)?;
	drop(partitioned);
	let mut shapes = Vec::new();
	let mut state = env.state_vector(QubitCount::new(2)?)?;
	let admitted = env.resources.close_coherent(
		source,
		&dispatch,
		&env.resources.preparation_inputs()?,
		Standalone(state.deployment().compiler_snapshot()?),
		Some(&mut library),
		|op| {
			if let super::AdmissionEvent::Profile(super::ProfileOperation::Gate(kind, _)) = op {
				shapes.push(kind);
			}
			Ok(())
		},
	)?;
	verify_eq!(shapes, [quest_compile::language::GateKind::Z])?;
	verify_eq!(library.len(), 1)?;
	let mut owner = admitted.materialize()?;
	state.x(1)?;
	owner.admit_run(&mut state)?.execute()?;
	verify_eq!(state.amplitude(2)?, -Complex64::ONE)
}

fn deployment(width: usize, rank: usize, ranks: usize) -> crate::Result<crate::DeploymentSnapshot> {
	Ok(crate::DeploymentSnapshot::new(
		quest_compile::DeploymentKind::StateVector,
		width,
		false,
		ranks > 1,
		false,
		rank,
		ranks,
		1u64.checked_shl(u32::try_from(width).map_err(|_| crate::Error::Overflow)?)
			.and_then(|n| n.checked_div(u64::try_from(ranks).ok()?))
			.ok_or(crate::Error::Overflow)?,
	)?)
}

#[gtest]
fn active_shapes_enforce_each_partition_before_any_native_upload() -> Result<()> {
	use crate::execution::profiles::tests::{complex_flip, matrix_routine};
	use quest_compile::{MatrixPolicy, NumericalOperator};
	let env = Environment::builder().build()?;
	let resources = &env.resources;
	let inputs = resources.preparation_inputs()?;
	let policy = MatrixPolicy::default();
	let signed = |matrix| -> Result<_> {
		let flip = matrix_routine(matrix)?;
		Ok(invoke! {
			routine flip[1] = ${flip};
			qubit[2] q;
			adjoint @ negctrl @ flip q[0], q[1];
		}?)
	};
	let diagonal = NumericalOperator::from_fn(2, policy, |row, col| {
		if row == col {
			Complex64::I
		} else {
			Complex64::ZERO
		}
	})?;
	let cases = [
		(invoke! {qubit[2] q; h q[0];}?, 2),
		(invoke! {qubit[2] q; ctrl @ s q[0],q[1];}?, 4),
		(
			invoke! {gate step a { s a; } qubit[2] q; negctrl @ step q[0],q[1];}?,
			2,
		),
		(
			invoke! {def pulse(qubit a, int n) {pow(n) @ x a;} qubit[2] q; pulse(q[0],0); pulse(q[1],1);}?,
			2,
		),
		(signed(complex_flip()?)?, 1),
		(signed(complex_flip()?.admit_unitary(0., policy, 64)?)?, 2),
		(signed(diagonal)?, 4),
	];
	for (source, max_ranks) in cases {
		let dispatch = prepare_dispatch(
			source.verified().runnable().or_fail()?,
			InterpreterLimits::default(),
		)?;
		for ranks in [4, 2, 1] {
			let result = resources.close_coherent(
				source.clone(),
				&dispatch,
				&inputs,
				Standalone(deployment(2, 0, ranks)?),
				None,
				|_| Ok(()),
			);
			if ranks > max_ranks {
				verify_true!(matches!(result, Err(crate::Error::Unsupported(_))))?;
			} else {
				drop(result?);
			}
			verify_eq!(env.allocated_bytes(), 0)?;
		}
	}
	Ok(())
}

#[gtest]
fn active_matrix_variants_agree_before_upload_and_preserve_every_complex_column() -> Result<()> {
	use crate::execution::profiles::tests::{complex_flip, matrix_routine};
	use Complex64 as C;
	use quest_compile::MatrixPolicy;
	let env = Environment::builder().build()?;
	for native in [false, true] {
		let matrix = complex_flip()?;
		let flip = matrix_routine(if native {
			matrix.admit_unitary(0., MatrixPolicy::default(), 64)?
		} else {
			matrix
		})?;
		let source = invoke! {
			routine flip[1] = ${flip};
			qubit[3] q;
			negctrl @ ctrl @ flip q[0],q[1],q[2];
			adjoint @ ctrl @ negctrl @ flip q[0],q[1],q[2];
		}?;
		let dispatch = prepare_dispatch(
			source.verified().runnable().or_fail()?,
			InterpreterLimits::default(),
		)?;
		let mut state = env.state_vector(QubitCount::new(3)?)?;
		let before = env.allocated_bytes();
		let admitted = env.resources.close_coherent(
			source,
			&dispatch,
			&env.resources.preparation_inputs()?,
			Standalone(state.deployment().compiler_snapshot()?),
			None,
			|_| Ok(()),
		)?;
		verify_true!(
			admitted
				.source()
				.verified()
				.runnable()
				.or_fail()?
				.owns(&dispatch)
		)?;
		verify_eq!(
			admitted.matrix_pair_ids().collect::<Vec<_>>(),
			[0, usize::from(!native)]
		)?;
		let report = admitted.preparation_report();
		verify_eq!(report.matrix_variants, 2)?;
		verify_eq!(report.matrix_pairs, if native { 1 } else { 2 })?;
		verify_gt!(
			env.allocated_bytes().checked_sub(before).or_fail()?,
			report.retained_bytes
		)?;
		let mut owner = admitted.materialize()?;
		verify_eq!(owner.preparation_report(), report)?;
		verify_eq!(owner.prepared_routine_profiles(), 2)?;
		verify_eq!(
			env.allocated_bytes().checked_sub(before),
			Some(report.retained_bytes)
		)?;
		for column in 0..8 {
			let mut input = [C::ZERO; 8];
			input[column] = C::ONE;
			state.init_pure(&input)?;
			owner.admit_run(&mut state)?.execute()?;
			// M|0> = |1>, M|1> = i|0>. Only control sectors 01 and 10 change.
			let (dest, phase) = match column {
				1 => (5, -C::I),
				5 => (1, C::ONE),
				2 => (6, C::ONE),
				6 => (2, C::I),
				_ => (column, C::ONE),
			};
			for row in 0..8 {
				verify_eq!(
					state.amplitude(row)?,
					if row == dest { phase } else { C::ZERO }
				)?;
			}
		}
	}
	Ok(())
}

#[gtest]
fn later_failed_binding_retains_original_cause_and_context_after_observer_refusal() -> Result<()> {
	use quest_compile::language::{classical::ValueError, vm::RuntimeCause};
	let env = Environment::builder().build()?;
	let source = invoke! {
		gate inner(theta) a { h a; rz(pi / theta) a; }
		gate outer(theta) a { x a; inner(1.0) a; inner(theta) a; }
		qubit q;
		float theta=0.0;
		h q;
		outer(theta) q;
	}?;
	let dispatch = prepare_dispatch(
		source.verified().runnable().or_fail()?,
		InterpreterLimits::default(),
	)?;
	let mut seen = 0usize;
	let mut observed = false;
	let result = env.resources.close_coherent(
		source,
		&dispatch,
		&env.resources.preparation_inputs()?,
		Standalone(deployment(1, 0, 1)?),
		None,
		|event| {
			seen = seen.saturating_add(1);
			observed |= matches!(event, super::AdmissionEvent::Profile(_));
			Err(crate::Error::Overflow)
		},
	);
	let Some(crate::Error::StructuredExecution(error)) = result.err() else {
		return fail!("expected a located binding failure");
	};
	verify_true!(matches!(
		error.cause,
		RuntimeCause::Value(ValueError::DivisionByZero)
	))?;
	verify_eq!(
		(error.completed_measurements, error.completed_resets),
		(0, 0)
	)?;
	verify_eq!(error.context.len(), 3)?;
	let location = format!("Rust source location: {}:", file!());
	verify_true!(
		error
			.diagnostic()
			.notes
			.iter()
			.any(|n| n.starts_with(&location))
	)?;
	verify_false!(observed)?;
	verify_eq!(seen, 1)?;
	verify_eq!(env.allocated_bytes(), 0)
}
mod storage;

#[gtest]
fn checked_exact_failure_keeps_its_bit_limit_and_a_new_binding_can_retry() -> Result<()> {
	use quest_compile::{
		Angle, Gate, QuantumRegionBuilder, Routine, Unitary,
		language::{angle, semantic::CompileLimits, symbolic, vm::RuntimeCause},
	};
	let mut region = QuantumRegionBuilder::new(1, 0)?;
	let theta = Angle::parameter(region.parameter("theta")?)?;
	// 10^4770 fits in 16,384 bits. Multiplication by 2^-1074 tips it over.
	let angle = theta.scaled_ratio(1.into(), format!("1{}", "0".repeat(4770)).parse()?)?;
	region.gate(Gate::Rz(angle), &[region.qubit(0)?], &[])?;
	let child = Routine::<Unitary>::from_region(&region.finish()?, CompileLimits::default())?;
	let env = Environment::builder().build()?;
	let resources = &env.resources;
	let bind = |actual: f64| -> Result<_> {
		let child = child.clone();
		let source = invoke! {
			routine child(theta)[1] = ${child};
			qubit q;
			x q;
			child(${actual}) q;
		}?;
		let dispatch = prepare_dispatch(
			source.verified().runnable().or_fail()?,
			InterpreterLimits::default(),
		)?;
		let (block, instruction, span) = source
			.verified()
			.program()
			.blocks
			.iter()
			.find_map(|block| {
				block
					.instructions
					.iter()
					.enumerate()
					.find_map(|(index, site)| {
						site.call_operands().map(|_| (block.id, index, site.span))
					})
			})
			.or_fail()?;
		let admitted = resources.close_coherent(
			source,
			&dispatch,
			&resources.preparation_inputs()?,
			Standalone(deployment(1, 0, 1)?),
			None,
			|_| Ok(()),
		);
		Ok((admitted, block, instruction, span))
	};
	let mut state = env.state_vector(QubitCount::new(1)?)?;
	state.init_zero()?;
	let mut survivor = bind(-0.)?.0?.materialize()?;
	let live = env.allocated_bytes();
	let (failed, block, instruction, span) = bind(f64::from_bits(1))?;
	let Some(crate::Error::StructuredExecution(error)) = failed.err() else {
		return fail!("expected the exact coefficient failure");
	};
	verify_true!(matches!(
		error.cause,
		RuntimeCause::Angle(angle::Error::Symbolic(symbolic::Error::Exact(
			symbolic::ExactError::CoefficientLimit
		)))
	))?;
	// The imported Rust routine has no CFG block. Its failure points at the caller.
	verify_eq!(error.block, Some(block))?;
	verify_eq!(error.context.len(), 1)?;
	verify_eq!(error.instruction, Some(instruction))?;
	verify_eq!(error.span.as_deref(), Some(&span.or_fail()?))?;
	verify_eq!(env.allocated_bytes(), live)?;
	verify_eq!(state.amplitude(0)?, Complex64::ONE)?;
	survivor.admit_run(&mut state)?.execute()?;
	verify_eq!(state.amplitude(1)?, Complex64::ONE)?;
	bind(0.)?
		.0?
		.materialize()?
		.admit_run(&mut state)?
		.execute()?;
	verify_eq!(state.amplitude(0)?, Complex64::ONE)
}

#[gtest]
#[expect(
	clippy::arithmetic_side_effects,
	reason = "bounded analytic two-qubit amplitudes"
)]
fn controlled_preparation_acts_on_both_input_columns_and_superposed_controls() -> Result<()> {
	use Complex64 as C;
	use proptest::test_runner::{Config, RngAlgorithm, TestCaseError, TestRng, TestRunner};
	use quest_compile::{
		Angle, Gate, QuantumRegionBuilder, Routine, Unitary, language::semantic::CompileLimits,
	};
	let env = Environment::builder().build()?;
	let resources = &env.resources;
	let phase = std::f64::consts::FRAC_PI_2;
	let scale = std::f64::consts::FRAC_1_SQRT_2;
	let check = |flip: bool, positive: bool, inverse: bool, turn: i8| -> Result<()> {
		let mut region = QuantumRegionBuilder::new(1, 0)?;
		let target = region.qubit(0)?;
		region.gate(Gate::H, &[target], &[])?;
		if flip {
			region.gate(Gate::X, &[target], &[])?;
		}
		region.global_phase(Angle::radians(phase)?, &[])?;
		let prep = Routine::<Unitary>::from_region(&region.finish()?, CompileLimits::default())?;
		let prep = if inverse { prep.adjoint() } else { prep };
		let source = if positive {
			invoke! {routine prep[1] = ${prep}; qubit[2] q; ctrl @ prep q[0],q[1];}?
		} else {
			invoke! {routine prep[1] = ${prep}; qubit[2] q; negctrl @ prep q[0],q[1];}?
		};
		let dispatch = prepare_dispatch(
			source.verified().runnable().or_fail()?,
			InterpreterLimits::default(),
		)?;
		let mut owner = resources
			.close_coherent(
				source,
				&dispatch,
				&resources.preparation_inputs()?,
				Standalone(deployment(2, 0, 1)?),
				None,
				|_| Ok(()),
			)?
			.materialize()?;
		let mut state = env.state_vector(QubitCount::new(2)?)?;
		for bit in 0..=1 {
			let mut input = [C::ZERO; 4];
			input[2 * bit] = C::from(scale);
			input[2 * bit + 1] = C::from_polar(scale, f64::from(turn) / 32.);
			state.init_pure(&input)?;
			let run = owner.admit_run(&mut state)?;
			let mut effect = None;
			let usage = allocation_counter::measure(|| effect = Some(run.execute()));
			effect.or_fail()??;
			verify_eq!(usage.count_total, 0)?;
			// X after H interchanges its rows. The adjoint interchanges columns.
			// They agree on forward |0> and differ by a relative sign on |1>.
			let active = usize::from(positive);
			for row in 0..4 {
				let expected = if row & 1 == active {
					let i = (row >> 1) ^ usize::from(flip && !inverse);
					let j = bit ^ usize::from(flip && inverse);
					let sign = if i & j == 1 { -scale } else { scale };
					input[2 * bit + active] * sign * if inverse { -C::I } else { C::I }
				} else {
					input[row]
				};
				// H, a scalar phase and at most one X, allowing binary64 roundoff.
				verify_that!(
					(state.amplitude(row)? - expected).norm(),
					le(12. * f64::EPSILON)
				)?;
			}
		}
		Ok(())
	};
	for flip in [false, true] {
		for positive in [false, true] {
			for inverse in [false, true] {
				check(flip, positive, inverse, 0)?;
			}
		}
	}
	let mut runner = TestRunner::new_with_rng(
		Config {
			cases: 16,
			failure_persistence: None,
			..Config::default()
		},
		TestRng::deterministic_rng(RngAlgorithm::ChaCha),
	);
	runner.run(
		&(
			proptest::bool::ANY,
			proptest::bool::ANY,
			proptest::bool::ANY,
			-96i8..=96,
		),
		|(flip, positive, inverse, turn)| {
			check(flip, positive, inverse, turn).map_err(|e| TestCaseError::fail(e.to_string()))
		},
	)?;
	Ok(())
}

#[gtest]
fn stale_or_ineligible_programs_never_reach_the_one_rank_observer() -> Result<()> {
	use crate::Error;
	use quest_compile::language::vm::direct::prepared::prepare_projected;
	let env = Environment::builder().build()?;
	let resources = &env.resources;
	let inputs = resources.preparation_inputs()?;
	let limits = InterpreterLimits::default();
	let mut observed = false;
	let mut observe = |_: super::AdmissionEvent<'_>| {
		observed = true;
		Ok(())
	};
	let build = || invoke! {qubit q; h q; x q;};
	let source = build()?;
	let stale = prepare_dispatch(build()?.verified().runnable().or_fail()?, limits)?;
	let projected = prepare_projected(source.verified().runnable().or_fail()?, limits, &|_, _| {
		false
	})?;
	for foreign in [stale, projected] {
		verify_true!(matches!(
			resources.close_coherent(
				source.clone(),
				&foreign,
				&inputs,
				Standalone(deployment(1, 0, 1)?),
				None,
				&mut observe
			),
			Err(Error::Value("prepared dispatch publication mismatch"))
		))?;
	}
	for excluded in [
		invoke! {input bool unused; qubit q; x q;}?,
		invoke! {qubit q; bool flag = true; if(flag) {x q;}}?,
		invoke! {qubit q; output bit m = measure q;}?,
		invoke! {qubit q; reset q;}?,
	] {
		let dispatch = prepare_dispatch(excluded.verified().runnable().or_fail()?, limits)?;
		verify_true!(matches!(
			resources.close_coherent(
				excluded,
				&dispatch,
				&inputs,
				Standalone(deployment(1, 0, 1)?),
				None,
				&mut observe
			),
			Err(Error::Unsupported(_))
		))?;
	}
	verify_false!(observed)?;
	let dispatch = prepare_dispatch(source.verified().runnable().or_fail()?, limits)?;
	let mut seen = 0usize;
	let refused = resources.close_coherent(
		source.clone(),
		&dispatch,
		&inputs,
		Standalone(deployment(1, 0, 1)?),
		None,
		|event| {
			if !matches!(event, super::AdmissionEvent::Profile(_)) {
				return Ok(());
			}
			seen = seen.saturating_add(1);
			Err(Error::Overflow)
		},
	);
	verify_true!(matches!(refused, Err(Error::Overflow)))?;
	verify_eq!(seen, 1)?;
	verify_eq!(env.allocated_bytes(), 0)?;
	let retry = resources.close_coherent(
		source,
		&dispatch,
		&inputs,
		Standalone(deployment(1, 0, 1)?),
		None,
		|event| {
			if !matches!(event, super::AdmissionEvent::Profile(_)) {
				return Ok(());
			}
			seen = seen.saturating_add(1);
			Ok(())
		},
	)?;
	verify_eq!(seen, 3)?;
	drop(retry.materialize()?);
	verify_eq!(env.allocated_bytes(), 0)
}

#[gtest]
fn frozen_array_agreement_preserves_each_singleton_axis_on_a_small_stack() -> Result<()> {
	std::thread::Builder::new()
		.stack_size(512 * 1024)
		.spawn(|| deep_agreement().map_err(|error| error.to_string()))?
		.join()
		.map_err(|_| std::io::Error::other("agreement thread failed"))?
		.map_err(std::io::Error::other)?;
	Ok(())
}

fn deep_agreement() -> Result<()> {
	use quest_compile::language::{
		semantic::CompileLimits,
		ssa::{InstructionKind, Type},
	};
	const RANK: usize = 16_384;
	let initial = invoke! { qubit q; output array[int[64],1] a; a[0]=7; }?;
	let mut previous = None;
	for rank in [1, RANK] {
		let mut table = initial.verified().program().clone();
		for slot in &mut table.slots {
			if let Type::Array { dimensions, .. } = &mut slot.ty {
				dimensions.resize(rank, 1);
			}
		}
		for item in table.blocks.iter_mut().flat_map(|b| &mut b.instructions) {
			if let InstructionKind::Store { place, .. } = &mut item.kind {
				place
					.indices
					.resize(rank, *place.indices.first().or_fail()?);
			}
		}
		let verified = table.verify_with_captures(
			initial.verified().captures().clone(),
			CompileLimits::default(),
		)?;
		let limits = InterpreterLimits::default();
		let dispatch = prepare_dispatch(verified.runnable().or_fail()?, limits)?;
		let handler: super::Matrix = super::matrix;
		let frozen = dispatch.close(limits, usize::MAX, Some(handler), |_| {})?;
		verify_eq!(frozen.output().steps, 8)?;
		// Version, progress, qubits, steps, one single-letter name, one
		// [array, length] per axis, and the signed 64-bit leaf.
		let length = rank
			.checked_mul(16)
			.and_then(|axes| axes.checked_add(81))
			.or_fail()?;
		let short = length.checked_sub(1).or_fail()?;
		if rank == RANK {
			let mut accepted = 0usize;
			let refused = crate::output_storage::stream(frozen.output(), short, |chunk| {
				accepted = accepted
					.checked_add(chunk.len())
					.ok_or(crate::Error::Overflow)?;
				Ok(())
			});
			verify_true!(matches!(refused,
				Err(crate::Error::Budget { requested, available }) if (requested, available) == (length, short)
			))?;
			verify_eq!(accepted, length.checked_sub(8).or_fail()?)?;
			let failed = crate::output_storage::stream(frozen.output(), length, |chunk| {
				if chunk == 7u64.to_le_bytes() {
					return Err(crate::Error::Value("refused leaf"));
				}
				Ok(())
			});
			verify_true!(matches!(failed, Err(crate::Error::Value("refused leaf"))))?;
		}
		let mut expected = [2u64, 0, 0, 1, 8, 1, 1]
			.into_iter()
			.flat_map(u64::to_le_bytes)
			.chain(*b"a")
			.chain(
				std::iter::repeat_n([0u64, 1], rank)
					.flatten()
					.flat_map(u64::to_le_bytes),
			)
			.chain([3u64, 64, 7].into_iter().flat_map(u64::to_le_bytes));
		let mut streamed = None;
		let heap = allocation_counter::measure(|| {
			streamed = Some(crate::output_storage::stream(
				frozen.output(),
				length,
				|chunk| {
					if !chunk.iter().all(|byte| Some(*byte) == expected.next()) {
						return Err(crate::Error::Value("unexpected frozen output"));
					}
					Ok(())
				},
			));
		});
		let written = streamed.or_fail()??;
		verify_eq!(written, length)?;
		if let Some(shallow) = previous {
			verify_eq!(written.checked_sub(shallow), Some((RANK - 1) * 16))?;
		}
		verify_eq!(expected.next(), None)?;
		verify_eq!(heap.bytes_total, 0)?;
		previous = Some(written);
	}
	Ok(())
}

#[gtest]
fn preparation_requires_the_observed_state_vector_before_any_upload() -> Result<()> {
	use crate::execution::profiles::tests::{complex_flip, matrix_routine};
	let env = Environment::builder().build()?;
	let flip = matrix_routine(complex_flip()?)?;
	let source = invoke! {routine flip[1] = ${flip}; qubit q; flip q;}?;
	let dispatch = prepare_dispatch(
		source.verified().runnable().or_fail()?,
		InterpreterLimits::default(),
	)?;
	let wider = env.state_vector(QubitCount::new(2)?)?;
	let density = env.density_matrix(QubitCount::new(1)?)?;
	let mut state = env.state_vector(QubitCount::new(1)?)?;
	state.init_zero()?;
	let before = env.allocated_bytes();
	let prepare = |deployment: crate::DeploymentSnapshot| {
		env.resources.close_coherent(
			source.clone(),
			&dispatch,
			&env.resources.preparation_inputs()?,
			Standalone(deployment),
			None,
			|_| Ok(()),
		)
	};
	for other in [
		wider.deployment().compiler_snapshot()?,
		density.deployment().compiler_snapshot()?,
	] {
		verify_true!(matches!(
			prepare(other),
			Err(crate::Error::RegisterMismatch)
		))?;
		verify_eq!(env.allocated_bytes(), before)?;
		verify_eq!(state.amplitude(0)?, Complex64::ONE)?;
	}
	let admitted = prepare(state.deployment().compiler_snapshot()?)?;
	verify_gt!(
		env.allocated_bytes().checked_sub(before).or_fail()?,
		admitted.preparation_report().retained_bytes
	)?;
	drop(admitted);
	verify_eq!(env.allocated_bytes(), before)?;
	verify_eq!(state.amplitude(0)?, Complex64::ONE)
}

mod agreement;
