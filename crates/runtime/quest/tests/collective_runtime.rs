#![cfg(all(feature = "mpi", quest_native_mpi))]
use googletest::prelude::*;
use quest::collective::{CollectiveEnvironment, MpiRuntime};
use quest::{
	Angle, Complex64, Control, ControlState, Gate, MatrixPolicy, MemoryBudget, NumericalOperator,
	OracleFragment, Outcome, QuantumRegionBuilder, QubitCount,
};
fn ranks(
	name: &str,
	count: &str,
	body: impl FnOnce() -> googletest::Result<()>,
) -> googletest::Result<()> {
	if std::env::var("QUEST_COLLECTIVE_TEST").as_deref() == Ok(name) {
		return body();
	}
	let output =
		quest_test_support::mpi::MpiTest::new(count.parse()?, std::time::Duration::from_secs(60))?
			.args(["--exact", name, "--nocapture", "--test-threads=1"])
			.env("QUEST_COLLECTIVE_TEST", name)
			.output()?;
	verify_that!(output.status.success(), eq(true)).with_failure_message(|| {
		format!(
			"{}\n{}\n{}",
			output.status,
			String::from_utf8_lossy(&output.stdout),
			String::from_utf8_lossy(&output.stderr)
		)
	})?;
	Ok(())
}

#[gtest]
fn collective_rejects_different_classical_results_and_step_counts() -> googletest::Result<()> {
	ranks(
		"collective_rejects_different_classical_results_and_step_counts",
		"2",
		|| {
			let runtime = MpiRuntime::initialize()?;
			let comm = runtime.world()?;
			quest_test_support::mpi::assert_rank_count(comm.size())?;
			let different = comm.rank() == 1;
			{
				let env = CollectiveEnvironment::builder(&comm).build()?;
				for source in [
					if different {
						"qubit[2] q; h q[0]; output int result=2;"
					} else {
						"qubit[2] q; h q[0]; output int result=1;"
					},
					if different {
						"qubit[2] q; h q[0]; int ignored=2; output int result=1;"
					} else {
						"qubit[2] q; h q[0]; output int result=1;"
					},
				] {
					let program = quest::Program::parse(source, "collective result")?
						.verify()?
						.compile()?;
					verify_that!(env.prepare_coherent(program).is_err(), eq(true))?;
					verify_that!(env.view().allocated_bytes(), eq(0))?;
				}
				let too_small = quest::Program::parse("qubit q; h q;", "mixed amplitudes")?
					.verify()?
					.compile()?;
				verify_that!(env.prepare_coherent(too_small).is_err(), eq(true))?;
				let program = quest::Program::parse(
					"qubit[2] q; h q[0]; output int result=7;",
					"common result",
				)?
				.verify()?
				.compile()?;
				let mut prepared = env.prepare_coherent(program)?;
				let mut register = env.state_vector(QubitCount::new(2)?)?;
				let result = prepared.run(&mut register)?;
				verify_that!(
					result.outputs["result"].as_scalar().or_fail()?.to_i128()?,
					eq(7)
				)?;
			}
			Ok(())
		},
	)
}
#[gtest]
#[expect(
	clippy::arithmetic_side_effects,
	reason = "Bounded two-qubit complex amplitude reference"
)]
fn finite_signed_rotation_preserves_phase_across_partitions() -> googletest::Result<()> {
	ranks(
		"finite_signed_rotation_preserves_phase_across_partitions",
		"2",
		|| {
			let runtime = MpiRuntime::initialize()?;
			let comm = runtime.world()?;
			quest_test_support::mpi::assert_rank_count(comm.size())?;
			let env = CollectiveEnvironment::builder(&comm).build()?;
			let mut region = QuantumRegionBuilder::new(2, 0)?;
			let control = region.qubit(0)?;
			let target = region.qubit(1)?;
			let negative = [Control::new(control, ControlState::Zero)];
			region.gate(Gate::H, &[control], &[])?;
			region.global_phase(Angle::pi(1, 4)?, &negative)?;
			region.gate(Gate::Rx(Angle::radians(-0.7)?), &[target], &negative)?;
			let program = quest::Program::from_region(region.finish()?, &[])?
				.verify()?
				.compile()?;
			let mut prepared = env.prepare_coherent(program)?;
			let mut state = env.state_vector_local(QubitCount::new(2)?)?;
			let half = std::f64::consts::FRAC_1_SQRT_2;
			let phase = Complex64::new(0.5, 0.5);
			let expected = if comm.rank() == 0 {
				[phase * 0.35_f64.cos(), Complex64::new(half, 0.)]
			} else {
				[
					phase * Complex64::new(0., 0.35_f64.sin()),
					Complex64::new(0., 0.),
				]
			};
			for _ in 0..2 {
				state.init_zero()?;
				prepared.run(&mut state)?;
				for (actual, reference) in state.read_local_amplitudes(0, 2)?.iter().zip(expected) {
					expect_lt!((*actual - reference).norm(), 1e-13);
				}
			}
			Ok(())
		},
	)
}

fn bell() -> quest::Result<quest::BoundRegion> {
	let mut p = QuantumRegionBuilder::new(2, 0)?;
	let a = p.qubit(0)?;
	let b = p.qubit(1)?;
	p.gate(Gate::H, &[a], &[])?;
	p.gate(Gate::X, &[b], &[Control::new(a, ControlState::One)])?;
	Ok(p.finish()?.bind(&[])?)
}
fn oracle(phase: f64) -> quest::Result<quest::BoundRegion> {
	let mut body = QuantumRegionBuilder::new(1, 0)?;
	let x = faer::Mat::from_fn(2, 2, |r, c| Complex64::new(f64::from(r != c), 0.));
	body.numerical(
		NumericalOperator::from_view(&x, MatrixPolicy::default())?,
		&[body.qubit(0)?],
		&[],
	)?;
	body.global_phase(Angle::radians(phase)?, &[])?;
	let fragment = OracleFragment::builder(body.finish()?.bind(&[])?)
		.matrix_tolerance(1e-12)?
		.build()?;
	let mut outer = QuantumRegionBuilder::new(2, 0)?;
	outer.oracle(&fragment, &[outer.qubit(1)?], &[])?;
	Ok(outer.finish()?.bind(&[])?)
}
#[gtest]
fn collective_prepared_bell_oracle_and_projection_preserve_mpi() -> googletest::Result<()> {
	ranks(
		"collective_prepared_bell_oracle_and_projection_preserve_mpi",
		"2",
		|| {
			let runtime = MpiRuntime::initialize()?;
			let comm = runtime.world()?;
			quest_test_support::mpi::assert_rank_count(comm.size())?;
			{
				let env = CollectiveEnvironment::builder(&comm).build()?;
				let mut register = env.state_vector(QubitCount::new(2)?)?;
				let deployment = register.deployment();
				expect_true!(deployment.is_distributed());
				expect_false!(deployment.is_density_matrix());
				expect_eq!(deployment.rank(), usize::try_from(env.rank())?);
				expect_eq!(deployment.nodes(), usize::try_from(env.size())?);
				expect_eq!(deployment.local_amplitudes(), 2);
				expect_eq!(deployment.compiler_snapshot()?.nodes(), 2);
				let mut prepared = env.prepare_coherent(
					quest::Program::from_bound_region((bell()?))?
						.verify()?
						.compile()?,
				)?;
				register.init_zero()?;
				prepared.run(&mut register)?;
				verify_that!(
					register.probability(0, Outcome::One)?.get(),
					near(0.5, 1e-13)
				)?;
				verify_that!(register.total_probability()?, near(1., 1e-13))?;
				register.project(0, Outcome::One)?;
				verify_that!(register.total_probability()?, near(0.5, 1e-13))?;
				let values = [
					Complex64::new(1., 0.),
					Complex64::new(0., 0.),
					Complex64::new(0., 0.),
					Complex64::new(0., 0.),
				];
				register.init_pure_from_root(0, (env.rank() == 0).then_some(values.as_slice()))?;
				let mut call = env.prepare_coherent(
					quest::Program::from_bound_region((oracle(0.37)?))?
						.verify()?
						.compile()?,
				)?;
				verify_that!(call.prepared_oracle_bodies(), eq(1))?;
				call.run(&mut register)?;
				verify_that!(
					register.probability(1, Outcome::One)?.get(),
					near(1., 1e-13)
				)?;
			}
			verify_that!(
				CollectiveEnvironment::builder(&comm).build().is_err(),
				eq(true)
			)?;
			verify_that!(runtime.is_active()?, eq(true))?;
			Ok(())
		},
	)
}
#[gtest]
fn collective_mismatched_payload_and_preflight_recover_together() -> googletest::Result<()> {
	ranks(
		"collective_mismatched_payload_and_preflight_recover_together",
		"2",
		|| {
			let runtime = MpiRuntime::initialize()?;
			let comm = runtime.world()?;
			quest_test_support::mpi::assert_rank_count(comm.size())?;
			let rank = comm.rank();
			{
				let env = CollectiveEnvironment::builder(&comm).build()?;
				verify_that!(
					env.prepare_coherent(
						quest::Program::from_bound_region(
							(oracle(if rank == 0 { 0.37 } else { 0.38 })?)
						)?
						.verify()?
						.compile()?
					)
					.is_err(),
					eq(true)
				)?;
				let mut register = env.state_vector(QubitCount::new(2)?)?;
				verify_that!(
					register
						.probability(if rank == 0 { 0 } else { 9 }, Outcome::One)
						.is_err(),
					eq(true)
				)?;
				verify_that!(register.init_pure_from_root(0, None).is_err(), eq(true))?;
				let mut plan = QuantumRegionBuilder::new(2, 1)?;
				plan.measure(plan.qubit(0)?, plan.bit(0)?)?;
				verify_that!(
					env.prepare_coherent(
						quest::Program::from_region(plan.finish()?, &[])?
							.verify()?
							.compile()?
					)
					.is_err(),
					eq(true)
				)?;
				let mut prepared = env.prepare_coherent(
					quest::Program::from_bound_region((bell()?))?
						.verify()?
						.compile()?,
				)?;
				register.init_zero()?;
				prepared.run(&mut register)?;
				verify_that!(register.total_probability()?, near(1., 1e-13))?;
			}
			Ok(())
		},
	)
}
#[gtest]
fn collective_budget_failure_precedes_native_allocation() -> googletest::Result<()> {
	ranks(
		"collective_budget_failure_precedes_native_allocation",
		"2",
		|| {
			let runtime = MpiRuntime::initialize()?;
			let comm = runtime.world()?;
			quest_test_support::mpi::assert_rank_count(comm.size())?;
			{
				let env = CollectiveEnvironment::builder(&comm)
					.memory_budget(MemoryBudget::new(128))
					.build()?;
				verify_that!(env.state_vector(QubitCount::new(4)?).is_err(), eq(true))?;
				verify_that!(env.view().allocated_bytes(), eq(0))?;
				verify_that!(
					env.prepare_coherent(
						quest::Program::from_bound_region((bell()?))?
							.verify()?
							.compile()?
					)
					.is_err(),
					eq(true)
				)?;
				verify_that!(env.view().allocated_bytes(), eq(0))?;
			}
			Ok(())
		},
	)
}
#[gtest]
fn collective_subgroups_execute_independent_schedules() -> googletest::Result<()> {
	ranks(
		"collective_subgroups_execute_independent_schedules",
		"4",
		|| {
			let runtime = MpiRuntime::initialize()?;
			let world = runtime.world()?;
			quest_test_support::mpi::assert_rank_count(world.size())?;
			let group = world.rank() / 2;
			let comm = world.split_power_of_two(2)?;
			{
				let env = CollectiveEnvironment::builder(&comm).build()?;
				let mut register = env.state_vector(QubitCount::new(2)?)?;
				register.init_zero()?;
				if group == 0 {
					let mut prepared = env.prepare_coherent(
						quest::Program::from_bound_region((bell()?))?
							.verify()?
							.compile()?,
					)?;
					prepared.run(&mut register)?;
					verify_that!(
						register.probability(0, Outcome::One)?.get(),
						near(0.5, 1e-13)
					)?;
				} else {
					let mut prepared = env.prepare_coherent(
						quest::Program::from_bound_region((oracle(0.2)?))?
							.verify()?
							.compile()?,
					)?;
					prepared.run(&mut register)?;
					prepared.run(&mut register)?;
					verify_that!(
						register.probability(1, Outcome::One)?.get(),
						near(0., 1e-13)
					)?;
				}
			}
			Ok(())
		},
	)
}

fn differing_semantics(case: usize, different: bool) -> quest::Result<quest::BoundRegion> {
	let mut p = QuantumRegionBuilder::new(3, 0)?;
	let a = p.qubit(0)?;
	let b = p.qubit(1)?;
	let c = p.qubit(2)?;
	match case {
		0 => {
			let sign = if different { -1. } else { 1. };
			let matrix = faer::Mat::from_fn(2, 2, |r, col| {
				Complex64::new(0., if r == col { sign } else { 0. })
			});
			p.numerical(
				NumericalOperator::from_view(&matrix, MatrixPolicy::default())?,
				&[a],
				&[],
			)?;
		}
		1 => {
			p.gate(
				Gate::X,
				&[a],
				&[Control::new(
					b,
					if different {
						ControlState::Zero
					} else {
						ControlState::One
					},
				)],
			)?;
		}
		2 => {
			let targets = if different { [a, b] } else { [b, a] };
			p.gate(Gate::Swap, &targets, &[])?;
		}
		3 => {
			p.global_phase(
				Angle::radians(if different { 0.4 } else { 0.3 })?,
				&[Control::new(c, ControlState::Zero)],
			)?;
		}
		4 => {
			let mut body = QuantumRegionBuilder::new(1, 0)?;
			body.gate(Gate::S, &[body.qubit(0)?], &[])?;
			let inner = OracleFragment::builder(body.finish()?.bind(&[])?)
				.matrix_tolerance(1e-12)?
				.build()?;
			let mut outer = QuantumRegionBuilder::new(1, 0)?;
			outer.oracle(&inner, &[outer.qubit(0)?], &[])?;
			let outer = OracleFragment::builder(outer.finish()?.bind(&[])?)
				.matrix_tolerance(1e-12)?
				.build()?;
			p.oracle(&if different { outer.adjoint() } else { outer }, &[a], &[])?;
		}
		_ => {
			p.gate(
				Gate::Rz(Angle::radians(if different { 0.1 } else { 0.2 })?),
				&[a],
				&[],
			)?;
		}
	}
	Ok(p.finish()?.bind(&[])?)
}
#[gtest]
fn collective_compares_full_semantics_and_prepared_identity() -> googletest::Result<()> {
	ranks(
		"collective_compares_full_semantics_and_prepared_identity",
		"2",
		|| {
			let runtime = MpiRuntime::initialize()?;
			let comm = runtime.world()?;
			quest_test_support::mpi::assert_rank_count(comm.size())?;
			let different = comm.rank() == 1;
			{
				let env = CollectiveEnvironment::builder(&comm).build()?;
				for case in 0..6 {
					verify_that!(
						env.prepare_coherent(
							quest::Program::from_bound_region(
								(differing_semantics(case, different)?)
							)?
							.verify()?
							.compile()?
						)
						.is_err(),
						eq(true)
					)?;
					verify_that!(env.view().allocated_bytes(), eq(0))?;
				}
				let mut register = env.state_vector(QubitCount::new(2)?)?;
				let mut first = env.prepare_coherent(
					quest::Program::from_bound_region((bell()?))?
						.verify()?
						.compile()?,
				)?;
				let mut second = env.prepare_coherent(
					quest::Program::from_bound_region((oracle(0.4)?))?
						.verify()?
						.compile()?,
				)?;
				register.init_zero()?;
				let rejected = if different {
					first.run(&mut register)
				} else {
					second.run(&mut register)
				};
				verify_that!(rejected.is_err(), eq(true))?;
				first.run(&mut register)?;
				verify_that!(register.total_probability()?, near(1., 1e-13))?;
			}
			Ok(())
		},
	)
}

#[gtest]
fn collective_rejects_different_cache_sharing_before_materialization() -> googletest::Result<()> {
	ranks(
		"collective_rejects_different_cache_sharing_before_materialization",
		"2",
		|| {
			let runtime = MpiRuntime::initialize()?;
			let comm = runtime.world()?;
			quest_test_support::mpi::assert_rank_count(comm.size())?;
			let shared = comm.rank() == 0;
			{
				let env = CollectiveEnvironment::builder(&comm).build()?;
				let values = faer::Mat::from_fn(2, 2, |r, c| Complex64::new(f64::from(r != c), 0.));
				let first = NumericalOperator::from_view(&values, MatrixPolicy::default())?;
				let second = if shared {
					first.clone()
				} else {
					NumericalOperator::from_view(&values, MatrixPolicy::default())?
				};
				let mut p = QuantumRegionBuilder::new(2, 0)?;
				p.numerical(first, &[p.qubit(0)?], &[])?;
				p.numerical(second, &[p.qubit(1)?], &[])?;
				verify_that!(
					env.prepare_coherent(
						quest::Program::from_region(p.finish()?, &[])?
							.verify()?
							.compile()?
					)
					.is_err(),
					eq(true)
				)?;
				verify_that!(env.view().allocated_bytes(), eq(0))?;
				let make_body = || -> quest::Result<OracleFragment> {
					let mut body = QuantumRegionBuilder::new(1, 0)?;
					body.gate(Gate::H, &[body.qubit(0)?], &[])?;
					Ok(OracleFragment::builder(body.finish()?.bind(&[])?)
						.matrix_tolerance(1e-12)?
						.build()?)
				};
				let first = make_body()?;
				let second = if shared { first.clone() } else { make_body()? };
				let mut p = QuantumRegionBuilder::new(2, 0)?;
				p.oracle(&first, &[p.qubit(0)?], &[])?;
				p.oracle(&second, &[p.qubit(1)?], &[])?;
				verify_that!(
					env.prepare_coherent(
						quest::Program::from_region(p.finish()?, &[])?
							.verify()?
							.compile()?
					)
					.is_err(),
					eq(true)
				)?;
				let mut register = env.state_vector(QubitCount::new(2)?)?;
				register.init_zero()?;
				let mut prepared = env.prepare_coherent(
					quest::Program::from_bound_region((bell()?))?
						.verify()?
						.compile()?,
				)?;
				prepared.run(&mut register)?;
				verify_that!(register.total_probability()?, near(1., 1e-13))?;
			}
			Ok(())
		},
	)
}

#[gtest]
fn rank_local_recipe_hits_preserve_the_collective_schedule_and_recovery() -> googletest::Result<()>
{
	ranks(
		"rank_local_recipe_hits_preserve_the_collective_schedule_and_recovery",
		"2",
		|| {
			use quest_compile::dispatch_recipe::{GateRecipeKey, GateRecipeLibrary, RecipeLimits};
			let runtime = MpiRuntime::initialize()?;
			let comm = runtime.world()?;
			quest_test_support::mpi::assert_rank_count(comm.size())?;
			let budget = 8 << 20;
			let env = CollectiveEnvironment::builder(&comm)
				.memory_budget(MemoryBudget::new(budget))
				.build()?;
			let mut library = GateRecipeLibrary::new(RecipeLimits::new(100, 1, 4096)?);
			let share = comm.rank() == 0;
			let action = if share {
				quest_compile::BoundGate::X
			} else {
				quest_compile::BoundGate::H
			};
			let key = GateRecipeKey::new(&quest_compile::GateAction::Gate(action))?;
			library.get_or_insert(key)?.or_fail()?;
			let mut leaf = QuantumRegionBuilder::new(1, 0)?;
			leaf.global_phase(Angle::radians(0.25)?, &[])?;
			let leaf = OracleFragment::builder(leaf.finish()?.bind(&[])?)
				.matrix_tolerance(1e-12)?
				.build()?;
			let mut builder = QuantumRegionBuilder::new(3, 0)?;
			let (a, b, c) = (builder.qubit(0)?, builder.qubit(1)?, builder.qubit(2)?);
			let negative = [Control::new(c, ControlState::Zero)];
			builder.global_phase(Angle::radians(0.25)?, &negative)?;
			builder.gate(Gate::X, &[a], &[])?;
			builder.gate(Gate::X, &[b], &[Control::new(a, ControlState::One)])?;
			builder.oracle(&leaf.adjoint(), &[b], &negative)?;
			let values = faer::Mat::from_fn(2, 2, |r, c| Complex64::new(f64::from(r != c), 0.));
			let matrix = NumericalOperator::from_view(&values, MatrixPolicy::default())?
				.admit_unitary(1e-12, MatrixPolicy::default(), 64)?;
			for sign in [ControlState::One, ControlState::Zero] {
				builder.numerical(matrix.clone(), &[b], &[Control::new(a, sign)])?;
			}
			let plan = quest::Program::from_region(builder.finish()?, &[])?
				.verify()?
				.compile()?;
			let mut prepared = env.prepare_coherent_with_library(plan.clone(), &mut library)?;
			let report = prepared.preparation_report();
			expect_eq!(report.static_gates, 4);
			expect_eq!(report.private_decompositions, if share { 2 } else { 3 });
			expect_eq!(report.shared_decompositions, usize::from(share));
			expect_eq!(report.matrix_variants, 2);
			expect_eq!(report.matrix_pairs, 1);
			expect_eq!(report.retained_bytes, env.view().allocated_bytes());

			// Only rank one runs out of room. Both ranks must release all new
			// reservations and retain their first owner's handles.
			let held = env.reserve_external_bytes(if share {
				0
			} else {
				budget.saturating_sub(report.retained_bytes)
			})?;
			let before = env.view().allocated_bytes();
			expect_true!(
				env.prepare_coherent_with_library(plan.clone(), &mut library)
					.is_err()
			);
			expect_eq!(env.view().allocated_bytes(), before);
			drop(held);
			drop(library);
			let ordinary = env.prepare_coherent(plan)?;
			expect_eq!(ordinary.preparation_report().private_decompositions, 3);
			expect_eq!(ordinary.preparation_report().shared_decompositions, 0);
			drop(ordinary);
			let mut state = env.state_vector_local(QubitCount::new(3)?)?;
			prepared.run(&mut state)?;
			let expected = if share { 1. } else { 0. };
			let amplitudes = state.read_local_amplitudes(1, 1)?;
			let actual = amplitudes.first().or_fail()?;
			expect_that!(actual.re, near(expected, 1e-13));
			expect_that!(actual.im, near(0., 1e-13));
			drop(state);
			drop(prepared);
			expect_eq!(env.view().allocated_bytes(), 0);
			Ok(())
		},
	)
}

#[gtest]
fn collective_prepares_target_publications_and_rejects_rank_target_mismatch() -> googletest::Result<()>
{
	ranks(
		"collective_prepares_target_publications_and_rejects_rank_target_mismatch",
		"2",
		|| {
			use quest::TargetOptimize;
			let runtime = MpiRuntime::initialize()?;
			let comm = runtime.world()?;
			quest_test_support::mpi::assert_rank_count(comm.size())?;
			{
				let env = CollectiveEnvironment::builder(&comm).build()?;
				let mut reg = env.state_vector_local(QubitCount::new(2)?)?;
				let target = reg.optimization_target()?;

				let exec = quest::Program::from_bound_region(bell()?)?.compile()?;
				let target_prog = exec.clone().optimize_for(&target)?;
				let mut prepared_prog = env.prepare_coherent(target_prog)?;
				expect_true!(prepared_prog.portable_plan().is_none());
				expect_eq!(prepared_prog.target_deployment(), Some(target.deployment()));
				expect_true!(prepared_prog.claim().is_some());
				reg.init_zero()?;
				prepared_prog.run(&mut reg)?;
				expect_that!(reg.probability(0, Outcome::Zero)?.get(), near(0.5, 1e-12));

				let target_region = bell()?.optimize_for(&target)?;
				let mut prepared_reg = env.prepare_coherent(target_region)?;
				expect_true!(prepared_reg.portable_plan().is_none());
				expect_eq!(prepared_reg.target_deployment(), Some(target.deployment()));
				reg.init_zero()?;
				prepared_reg.run(&mut reg)?;
				expect_that!(reg.probability(1, Outcome::One)?.get(), near(0.5, 1e-12));

				// Rank 0 passes a TargetProgram while rank 1 passes a portable Program<Executable>.
				let mismatch = if comm.rank() == 0 {
					let tp = exec.optimize_for(&target)?;
					env.prepare_coherent(tp)
				} else {
					env.prepare_coherent(exec)
				};
				expect_true!(matches!(mismatch, Err(quest::Error::Rejected(_))));
			}
			Ok(())
		},
	)
}
