//! The native transform executor over MPI: the CPU tests' differential, with a system
//! bit in the rank prefix, and the rejections only several ranks can disagree about.
#![cfg(all(feature = "qsvt", feature = "mpi", quest_native_mpi))]
#![allow(
	clippy::arithmetic_side_effects,
	clippy::indexing_slicing,
	reason = "registers of at most 512 amplitudes over at most eight ranks"
)]
#[path = "../examples/support/mpi.rs"]
mod coordination;
#[path = "support/envelope_components.rs"]
mod envelope_components;
#[path = "support/prepared_source.rs"]
mod support;

use googletest::prelude::*;
use quest::collective::{CollectiveEnvironment, NodePlacement};
use quest::qsvt::{
	Error,
	matching::collective::PreparedMatching,
	matching_lcu::{MatchingLcuLimits, PreparedMatchingLcu},
	source_transform::{
		Applied, Controls, ExecutionEnvelope, ExecutionLimits, PreparedSource,
		PreparedSourceTransform, SourceRegister, TransformLimits,
	},
};
use quest::{Complex64, MemoryBudget, QubitCount};
use quest_qsvt::NumericalPolicy;
use quest_qsvt::matching::MatchingEncoding;
use quest_qsvt::replay::{ReplayEncoding, ReplayTransform, TransformSchedule};
use support::{Amplitudes, DEGREE, Layout};

type Environment<'comm, 'runtime> = CollectiveEnvironment<'comm, 'runtime>;

/// The weighted sums' layout with system bit 0 exchanged for the first selector, so that
/// the top qubit, which is in every rank prefix, routes the matching.
fn layout() -> Result<Layout> {
	Ok(Layout {
		targets: vec![2, 8, 4, 1, 5],
		selectors: vec![0, 3],
		..support::weighted_layout()?
	})
}
fn prepare_matching<'env, 'comm, 'runtime>(
	environment: &'env Environment<'comm, 'runtime>,
	encoding: &MatchingEncoding,
	layout: &Layout,
	limits: ExecutionLimits,
) -> Result<PreparedMatching<'env, 'comm, 'runtime>> {
	let comm = environment.communicator();
	let shard = support::shard(
		encoding,
		usize::try_from(comm.rank())?,
		usize::try_from(comm.size())?,
	)?;
	Ok(environment.prepare_matching(shard, layout.count, layout.targets.clone(), limits)?)
}
fn prepare_weighted_sum<'env, 'comm, 'runtime>(
	environment: &'env Environment<'comm, 'runtime>,
	terms: &[(Complex64, MatchingEncoding)],
	layout: &Layout,
	limits: MatchingLcuLimits,
) -> Result<PreparedMatchingLcu<'env, Environment<'comm, 'runtime>>> {
	let children = terms
		.iter()
		.map(|(weight, encoding)| {
			let child =
				prepare_matching(environment, encoding, layout, ExecutionLimits::default())?;
			Ok((*weight, child))
		})
		.collect::<Result<Vec<_>>>()?;
	Ok(environment.prepare_matching_lcu(children, layout.selectors.clone(), limits)?)
}

/// What an apply reports stays within what it was admitted for.
fn within_envelope(applied: Applied, crosses_ranks: bool) -> Result<()> {
	let (envelope, routing) = (applied.envelope, applied.telemetry.routing);
	verify_that!(applied.telemetry.exact, eq(true))?;
	for bytes in [
		routing.point_to_point_sent_bytes,
		routing.point_to_point_received_bytes,
	] {
		verify_that!(bytes, le(envelope.rank_application_bytes))?;
		verify_that!(bytes > 0, eq(crosses_ranks))?;
	}
	verify_that!(routing.coordination_calls, gt(0))?;
	verify_that!(routing.coordination_calls, le(envelope.control_calls))
}
fn compare<'env, 'comm, 'runtime, S>(
	environment: &'env Environment<'comm, 'runtime>,
	prepared: &mut PreparedSourceTransform<'env, S>,
	portable: &ReplayTransform<impl ReplayEncoding>,
	layout: &Layout,
	children_per_query: usize,
) -> Result<()>
where
	S: PreparedSource<'env, Context = Environment<'comm, 'runtime>>,
{
	let mut register = environment.state_vector_local(layout.count)?;
	support::differential(
		&mut register,
		(layout.count, &layout.transform(), layout.controls()?),
		|block, adjoint| portable.apply_reference(block, adjoint, NumericalPolicy::default()),
		|| environment.view().allocated_bytes(),
		|register: &mut SourceRegister<'_, 'env, S>, adjoint, controls| {
			prepared.apply(register, adjoint, controls)
		},
		|applied| {
			within_envelope(applied, environment.communicator().size() > 1)?;
			verify_that!(applied.telemetry.source_queries, eq(DEGREE))?;
			verify_that!(
				applied.telemetry.child_events,
				eq(DEGREE * children_per_query)
			)
		},
	)
}

#[gtest]
fn a_remapped_matching_matches_the_reference_across_ranks() -> Result<()> {
	support::on_ranks(
		"a_remapped_matching_matches_the_reference_across_ranks",
		&[2, 4],
		|comm| {
			let environment = CollectiveEnvironment::builder(comm).build()?;
			let portable = support::transform(support::matching(0, 1.)?)?;
			let width = portable.encoding().num_qubits();
			let mut layout = Layout {
				count: QubitCount::new(width + 2)?,
				targets: (1..=width).rev().collect(),
				selectors: vec![],
				response: 0,
				outer: width - 1,
			};
			// The system bit moves to the rank prefix, and the spectator takes its place.
			layout.targets[1] = width + 1;
			let source = prepare_matching(
				&environment,
				portable.encoding(),
				&layout,
				ExecutionLimits::default(),
			)?;
			let mut prepared = PreparedSourceTransform::prepare(
				source,
				layout.response,
				portable.schedule().clone().interleaved(),
				TransformLimits::default(),
			)?;
			compare(&environment, &mut prepared, &portable, &layout, 1)
		},
	)
}

fn compare_weighted_sum(environment: &Environment<'_, '_>, edge: bool) -> Result<()> {
	let terms = support::terms(edge)?;
	let layout = layout()?;
	let source = prepare_weighted_sum(environment, &terms, &layout, MatchingLcuLimits::default())?;
	let portable = support::transform(support::weighted_sum(terms)?)?;
	let mut prepared = PreparedSourceTransform::prepare(
		source,
		layout.response,
		portable.schedule().clone().interleaved(),
		TransformLimits::default(),
	)?;
	let children = if edge { 4 } else { 3 };
	compare(environment, &mut prepared, &portable, &layout, children)
}
#[gtest]
fn a_weighted_sum_matches_the_reference_across_ranks() -> Result<()> {
	support::on_ranks(
		"a_weighted_sum_matches_the_reference_across_ranks",
		&[2, 4],
		|comm| {
			let environment = CollectiveEnvironment::builder(comm).build()?;
			compare_weighted_sum(&environment, false)?;
			compare_weighted_sum(&environment, true)
		},
	)
}

/// The shard, the common schedule and no layout: two steps, and the same transform.
#[gtest]
fn the_standard_layout_needs_only_a_shard_and_a_schedule() -> Result<()> {
	support::on_ranks(
		"the_standard_layout_needs_only_a_shard_and_a_schedule",
		&[2, 4],
		|comm| {
			let environment = CollectiveEnvironment::builder(comm).build()?;
			let (rank, ranks) = (usize::try_from(comm.rank())?, usize::try_from(comm.size())?);
			let encoding = support::matching(0, 1.)?;
			let portable = support::transform(encoding.clone())?;
			let other = support::transform(support::matching(1, 1.)?)?;
			let before = environment.view().allocated_bytes();
			let first = support::next_sequence(&environment)?;
			let mismatched = environment.prepare_matching_transform(
				support::shard(&encoding, rank, ranks)?,
				other.schedule().clone(),
				TransformLimits::default(),
			);
			verify_that!(mismatched.is_err(), eq(true))?;
			verify_that!(environment.view().allocated_bytes(), eq(before))?;
			verify_that!(support::next_sequence(&environment)?, eq(first + 3))?;

			let mut prepared = environment.prepare_matching_transform(
				support::shard(&encoding, rank, ranks)?,
				portable.schedule().clone(),
				TransformLimits::default(),
			)?;
			let layout: Vec<_> = (0..=encoding.num_qubits()).collect();
			let mut register = environment.state_vector_local(prepared.num_qubits())?;
			support::differential(
				&mut register,
				(prepared.num_qubits(), &layout, [Controls::NONE; 3]),
				|block, adjoint| {
					portable.apply_reference(block, adjoint, NumericalPolicy::default())
				},
				|| environment.view().allocated_bytes(),
				|register, adjoint, controls| prepared.apply(register, adjoint, controls),
				|applied| verify_that!(applied.telemetry.source_queries, eq(2 * DEGREE)),
			)
		},
	)
}

/// The three-term weighted sum's transform.
fn weighted_transform<'env, 'comm, 'runtime>(
	environment: &'env Environment<'comm, 'runtime>,
	limits: ExecutionLimits,
) -> Result<PreparedSourceTransform<'env, PreparedMatchingLcu<'env, Environment<'comm, 'runtime>>>>
{
	let terms = support::terms(false)?;
	let layout = layout()?;
	let source = prepare_weighted_sum(environment, &terms, &layout, MatchingLcuLimits::default())?;
	let portable = support::transform(support::weighted_sum(terms)?)?;
	Ok(PreparedSourceTransform::prepare(
		source,
		layout.response,
		portable.schedule().clone().interleaved(),
		TransformLimits {
			execution: limits,
			..TransformLimits::default()
		},
	)?)
}

/// Each of the seven components is checked, on every rank alike.
#[gtest]
fn an_apply_over_any_ceiling_is_rejected_on_every_rank() -> Result<()> {
	support::on_ranks(
		"an_apply_over_any_ceiling_is_rejected_on_every_rank",
		&[2, 4],
		|comm| {
			let environment = CollectiveEnvironment::builder(comm).build()?;
			let count = layout()?.count;
			let mut register = environment.state_vector_local(count)?;
			register.load(&support::state(count))?;
			// Shards differ in size, so the common ceiling is the largest rank's envelope.
			let probe = weighted_transform(&environment, ExecutionLimits::default())?;
			let mut ceiling = probe.admit(&register, false, Controls::NONE)?;
			ceiling.live_peak_bytes = coordination::maximum(comm, ceiling.live_peak_bytes)?;
			drop(probe);
			let exact = weighted_transform(&environment, ExecutionLimits { ceiling })?;
			exact.admit(&register, false, Controls::NONE)?;
			drop(exact);
			for (name, component) in envelope_components::COMPONENTS {
				let mut below: ExecutionEnvelope = ceiling;
				*component(&mut below) = component(&mut below)
					.checked_sub(1)
					.or_fail()
					.with_failure_message(|| format!("{name} is zero over MPI"))?;
				let mut prepared =
					weighted_transform(&environment, ExecutionLimits { ceiling: below })?;
				let error = support::rejection(
					&mut register,
					|| environment.view().allocated_bytes(),
					|register| prepared.apply(register, false, Controls::NONE),
				)?;
				let named = matches!(error, Error::Ceiling { component, .. } if component == name);
				// A rank below the ceiling reports its peer's rejection.
				verify_that!(coordination::maximum(comm, usize::from(named))?, eq(1))
					.with_failure_message(|| format!("{name}: {error}"))?;
			}
			Ok(())
		},
	)
}

/// The register, the controls, the schedule and the limits are common inputs.
#[gtest]
fn inputs_that_differ_between_ranks_are_rejected_without_change() -> Result<()> {
	support::on_ranks(
		"inputs_that_differ_between_ranks_are_rejected_without_change",
		&[2, 4],
		|comm| {
			let environment = CollectiveEnvironment::builder(comm).build()?;
			let layout = layout()?;
			let bytes = || environment.view().allocated_bytes();
			let first_rank = comm.rank() == 0;
			let mut prepared = weighted_transform(&environment, ExecutionLimits::default())?;
			let mut register = environment.state_vector_local(layout.count)?;
			register.load(&support::state(layout.count))?;
			let outer = 1 << layout.outer;
			for (name, adjoint, controls) in [
				(
					"control value",
					false,
					Controls::new(outer, if first_rank { outer } else { 0 })?,
				),
				(
					"control mask",
					false,
					Controls::new(if first_rank { outer } else { 0 }, 0)?,
				),
				("orientation", first_rank, Controls::NONE),
				(
					"controls on one rank's target",
					false,
					Controls::new(
						if first_rank {
							1 << layout.targets[0]
						} else {
							outer
						},
						0,
					)?,
				),
			] {
				support::rejection(&mut register, bytes, |register| {
					prepared.apply(register, adjoint, controls)
				})
				.with_failure_message(|| name.to_owned())?;
			}
			drop(prepared);

			let encoding = support::matching(0, 1.)?;
			let phases = |phase: f64| {
				TransformSchedule::from_parts(
					encoding.descriptor()?,
					vec![phase],
					0.,
					NumericalPolicy::default(),
				)
			};
			let limits = TransformLimits::default();
			let response = layout.response;
			for (name, response, phase, limits) in [
				(
					"schedule",
					response,
					if first_rank { 0.1 } else { 0.2 },
					limits,
				),
				(
					"response",
					if first_rank { response } else { 0 },
					0.1,
					limits,
				),
				(
					"limits",
					response,
					0.1,
					TransformLimits {
						max_degree: 5 + usize::from(first_rank),
						..limits
					},
				),
			] {
				let before = bytes();
				let source =
					prepare_matching(&environment, &encoding, &layout, ExecutionLimits::default())?;
				let rejected =
					PreparedSourceTransform::prepare(source, response, phases(phase)?, limits);
				verify_that!(rejected.is_err(), eq(true))
					.with_failure_message(|| name.to_owned())?;
				verify_that!(bytes(), eq(before))?;
			}
			Ok(())
		},
	)
}

/// A process has one environment, so only the width can differ here.
#[gtest]
fn a_register_of_another_width_is_rejected_on_every_rank() -> Result<()> {
	support::on_ranks(
		"a_register_of_another_width_is_rejected_on_every_rank",
		&[2],
		|comm| {
			let environment = CollectiveEnvironment::builder(comm).build()?;
			let mut prepared = weighted_transform(&environment, ExecutionLimits::default())?;
			let wider = QubitCount::new(layout()?.count.get() + 1)?;
			let mut register = environment.state_vector_local(wider)?;
			register.init_zero()?;
			let error = support::rejection(
				&mut register,
				|| environment.view().allocated_bytes(),
				|register| prepared.apply(register, false, Controls::NONE),
			)?;
			verify_that!(
				matches!(error, Error::Runtime(quest::Error::RegisterMismatch)),
				eq(true)
			)
			.with_failure_message(|| error.to_string())
		},
	)
}

/// Placement is set once, on the builder. On a node that is exactly full there is no room
/// for what an apply's admission allocates.
#[gtest]
fn an_apply_must_fit_the_node() -> Result<()> {
	support::on_ranks("an_apply_must_fit_the_node", &[2], |comm| {
		let ranks_per_node = usize::try_from(comm.size())?;
		// Far more than the owners need, and filled below by a reservation alone.
		let budget = 1_usize << 30;
		let environment = CollectiveEnvironment::builder(comm)
			.memory_budget(MemoryBudget::new(2 * budget))
			.node_placement(NodePlacement {
				ranks_per_node,
				node_budget: MemoryBudget::new(ranks_per_node * budget),
			})
			.build()?;
		let count = layout()?.count;
		let mut prepared = weighted_transform(&environment, ExecutionLimits::default())?;
		let mut register = environment.state_vector_local(count)?;
		register.load(&support::state(count))?;
		prepared.apply(&mut register, false, Controls::NONE)?;
		register.load(&support::state(count))?;
		let live = coordination::maximum(comm, environment.view().allocated_bytes())?;
		let pressure = environment.reserve_external_bytes(budget - live)?;
		let error = support::rejection(
			&mut register,
			|| environment.view().allocated_bytes(),
			|register| prepared.apply(register, false, Controls::NONE),
		)?;
		verify_that!(
			matches!(error, Error::Runtime(quest::Error::Budget { .. })),
			eq(true)
		)
		.with_failure_message(|| error.to_string())?;
		drop(pressure);
		prepared.apply(&mut register, false, Controls::NONE)?;
		Ok(())
	})
}

/// One top-level call is one step, however many queries it makes. Nothing can then
/// reject after the register has changed (issue #21).
#[gtest]
fn an_admit_and_an_apply_each_consume_one_sequence_number_on_every_rank() -> Result<()> {
	support::on_ranks(
		"an_admit_and_an_apply_each_consume_one_sequence_number_on_every_rank",
		&[2, 4],
		|comm| {
			let environment = CollectiveEnvironment::builder(comm).build()?;
			let mut prepared = weighted_transform(&environment, ExecutionLimits::default())?;
			let mut register = environment.state_vector_local(layout()?.count)?;
			register.init_zero()?;
			let first = support::next_sequence(&environment)?;
			prepared.admit(&register, false, Controls::NONE)?;
			verify_that!(support::next_sequence(&environment)?, eq(first + 2))?;
			prepared.apply(&mut register, false, Controls::NONE)?;
			verify_that!(support::next_sequence(&environment)?, eq(first + 4))
		},
	)
}

/// A rejected preparation drops the source it consumed after its step: a drop during
/// admission would abort the job.
#[gtest]
fn a_rejected_preparation_gives_back_its_source_on_every_rank() -> Result<()> {
	support::on_ranks(
		"a_rejected_preparation_gives_back_its_source_on_every_rank",
		&[2],
		|comm| {
			let environment = CollectiveEnvironment::builder(comm).build()?;
			let terms = support::terms(false)?;
			let layout = layout()?;
			let portable = support::transform(support::weighted_sum(terms.clone())?)?;
			let before = environment.view().allocated_bytes();
			let source =
				prepare_weighted_sum(&environment, &terms, &layout, MatchingLcuLimits::default())?;
			let first = support::next_sequence(&environment)?;
			let rejected = PreparedSourceTransform::prepare(
				source,
				layout.targets[0],
				portable.schedule().clone(),
				TransformLimits::default(),
			);
			verify_that!(rejected.is_err(), eq(true))?;
			verify_that!(support::next_sequence(&environment)?, eq(first + 2))?;
			verify_that!(environment.view().allocated_bytes(), eq(before))
		},
	)
}
