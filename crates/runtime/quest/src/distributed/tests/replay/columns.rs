//! Closed coherent jobs on the same independent examples at every rank count.
use super::{
	C, Error, ExecutionContext, Job, Limits, Operation, Placement, StateVector, assert_rank_count,
	publication, run, supervise,
};
use crate::{
	error::BackendResult as _,
	register::pack,
	routine_calls::{TOLERANCE, caller, examples, expected_output, expected_profiles, routines},
	values::{bytes_for, reserve_vec},
};
use googletest::prelude::*;

// A failed local comparison must not leave peers entering another run.
pub(super) fn on_each_rank<T>(
	job: &Job<'_>,
	check: impl FnOnce() -> Result<T>,
) -> crate::Result<T> {
	job.environment.step(Operation::CheckExamples, &[], |step| {
		let value = check().map_err(|error| {
			eprintln!("rank {}: {error}", job.rank());
			Error::Value("independent routine comparison failed")
		})?;
		step.commit(value, |value, _| Ok(value))
	})
}

impl StateVector<'_, '_> {
	#[expect(
		clippy::needless_pass_by_ref_mut,
		reason = "Requires an exclusive register handle"
	)]
	fn basis(&mut self, index: usize) -> crate::Result<()> {
		self.job
			.environment
			.step(Operation::InitBasis, &[], |step| {
				let state = self.selected(step)?;
				state.require_determinate()?;
				if index >= state.dimension() {
					return Err(Error::Index {
						index,
						bound: state.dimension(),
					});
				}
				let basis = i64::try_from(index).map_err(|_| Error::Overflow)?;
				step.require_equal(&basis.to_le_bytes());
				step.commit(state, |mut state, _| {
					quest_sys::init_classical_state(state.pin(), basis)
						.context("initializing a basis column")
				})
			})
	}

	#[expect(
		clippy::needless_pass_by_ref_mut,
		reason = "Requires an exclusive register handle"
	)]
	pub(super) fn superposition(&mut self, input: &[C]) -> crate::Result<()> {
		self.job
			.environment
			.step(Operation::InitSuperposition, &[], |step| {
				let state = self.selected(step)?;
				state.require_determinate()?;
				if input.len() != state.dimension() {
					return Err(Error::Value("incorrect test input width"));
				}
				let storage = state.resources().reserve(bytes_for(input.len(), 3)?)?;
				let amplitudes = pack(input.iter().copied(), input.len())?;
				step.require_equal_with(|sink| {
					for x in &amplitudes {
						sink.write_float(x.re);
						sink.write_float(x.im);
					}
				});
				step.commit(
					(state, storage, amplitudes),
					|(mut state, _storage, amplitudes), _| {
						quest_sys::init_arbitrary_pure_state(state.pin(), &amplitudes)
							.context("initializing a superposition")
					},
				)
			})
	}

	// Every rank requests the entire small result in the same global order.
	pub(super) fn column(&self) -> crate::Result<Vec<C>> {
		self.job
			.environment
			.step(Operation::ReadColumn, &[], |step| {
				let state = self.selected(step)?;
				state.require_determinate()?;
				let count = state.dimension();
				let storage = state.resources().reserve(bytes_for(count, 1)?)?;
				let entries = reserve_vec(count)?;
				step.commit(
					(state, storage, entries),
					|(state, _storage, mut entries), _| {
						for index in 0..count {
							entries.push(state.amplitude(index)?);
						}
						Ok(entries)
					},
				)
			})
	}
}

#[derive(Default, Debug)]
struct Comparisons {
	columns: usize,
	superpositions: usize,
	worst_column: f64,
	worst_state: f64,
}

impl Comparisons {
	#[expect(
		clippy::arithmetic_side_effects,
		reason = "At most 64 amplitudes per input and 2,064 complete columns"
	)]
	fn compare(
		&mut self,
		job: &Job<'_>,
		index: usize,
		case: &routines::Case,
		width: usize,
		low: usize,
	) -> crate::Result<()> {
		let mut state = job.state_vector(width + low)?;
		let register = job.view().allocated_bytes();
		let plan = job.prepare_coherent(&state, || publication(caller(&case.routines, low)?))?;
		let (progress, samples) = on_each_rank(job, || {
			let deployment = state.deployment();
			verify_eq!(deployment.rank(), job.rank())?;
			verify_eq!(deployment.nodes(), job.ranks())?;
			verify_eq!(deployment.distributed(), job.ranks() > 1)?;
			verify_eq!(deployment.width(), width + low)?;
			verify_eq!(
				deployment.local_amplitudes(),
				(1 << (width + low)) / u64::try_from(job.ranks())?
			)?;
			let (profiles, pairs) = expected_profiles(&case.routines)?;
			let report = plan.preparation_report();
			verify_eq!(
				job.view().allocated_bytes(),
				register + report.retained_bytes
			)?;
			verify_eq!(plan.prepared_routine_profiles(), profiles)?;
			verify_eq!(
				(report.matrix_pairs, report.matrix_variants),
				(pairs, pairs)
			)?;
			Ok((expected_output(&case.routines, low)?, examples(case, low)?))
		})?;
		for (sample, example) in samples.into_iter().enumerate() {
			let basis = sample < (1 << progress.allocated_qubits);
			if basis {
				state.basis(sample)?;
			} else {
				state.superposition(&example.input)?;
			}
			let output = plan.run(&mut state)?;
			let actual = state.column()?;
			let error = on_each_rank(job, || {
				verify_eq!(output, progress)?;
				// Exact X and identity sectors in the two fixed definitions.
				if basis
					&& ((width == 2 && (sample >> low) & 1 == 1)
						|| (width == 3 && !matches!(sample, 1 | 3)))
				{
					verify_eq!(actual, example.expected)?;
				}
				let worst = actual
					.iter()
					.zip(&example.expected)
					.map(|(got, want)| (got - want).norm())
					.fold(0., f64::max);
				routines::compare(&[example.expected], &[actual], TOLERANCE).with_failure_message(
					|| format!("case {index}, low spectators {low}, sample {sample}"),
				)?;
				Ok(worst)
			})?;
			if basis {
				self.columns += 1;
				self.worst_column = self.worst_column.max(error);
			} else {
				self.superpositions += 1;
				self.worst_state = self.worst_state.max(error);
			}
		}
		plan.release()?;
		on_each_rank(job, || verify_eq!(job.view().allocated_bytes(), register))?;
		state.release()
	}
}

#[gtest]
fn all_ranks_match_every_complex_column_and_superposition() -> Result<()> {
	if !supervise(
		"replay::columns::all_ranks_match_every_complex_column_and_superposition",
		&[1, 2, 4],
	)? {
		return Ok(());
	}
	let (rank, ranks, totals) = run(Placement::World, Limits::default(), |job| {
		let mut totals = Comparisons::default();
		for (index, case) in routines::cases().enumerate() {
			let width = case
				.routines
				.last()
				.ok_or(Error::Value("missing entry"))?
				.width;
			let low = match width {
				2 => 1,
				4 => 2,
				_ => 0,
			};
			totals.compare(job, index, &case, width, low)?;
		}
		Ok((job.rank(), job.ranks(), totals))
	})?
	.or_fail()?;
	assert_rank_count(i32::try_from(ranks)?)?;
	println!("common callers {rank}/{ranks} {totals:?}");
	verify_eq!((totals.columns, totals.superpositions), (2064, 67))
}

fn refuse_and_recover(
	job: &Job<'_>,
	case: &routines::Case,
	size: usize,
	low: usize,
	local: usize,
) -> crate::Result<()> {
	use super::invoke;
	let mut state = job.state_vector(size)?;
	state.basis(1)?;
	let before = state.column()?;
	let live = job.view().allocated_bytes();
	let refusal = job
		.prepare_coherent(&state, || publication(caller(&case.routines, low)?))
		.err();
	let after = state.column()?;
	on_each_rank(job, || {
		verify_eq!(state.deployment().local_amplitudes(), u64::try_from(local)?)?;
		verify_true!(matches!(
			&refusal,
			Some(Error::Unsupported(
				"distributed communication buffer cannot hold the gate's mixed amplitudes"
			))
		))
		.with_failure_message(|| format!("width {size}, {local} amplitudes: {refusal:?}"))?;
		verify_eq!(job.view().allocated_bytes(), live)?;
		verify_eq!(after, before)
	})?;
	// The same register can immediately run a diagonal gate, even with a
	// single local amplitude. Its global minus sign is observable here.
	let recovery = job.prepare_coherent(&state, || {
		publication(match size {
			2 => invoke! { qubit[2] q; z q[0]; }?,
			4 => invoke! { qubit[4] q; z q[0]; }?,
			5 => invoke! { qubit[5] q; z q[0]; }?,
			_ => return Err(Error::Value("unexpected fixture width")),
		})
	})?;
	recovery.run(&mut state)?;
	let result = state.column()?;
	recovery.release()?;
	on_each_rank(job, || {
		verify_eq!(job.view().allocated_bytes(), live)?;
		for (row, amplitude) in result.into_iter().enumerate() {
			verify_eq!(amplitude, if row == 1 { -C::ONE } else { C::ZERO })?;
		}
		Ok(())
	})?;
	state.release()
}

#[gtest]
#[expect(
	clippy::arithmetic_side_effects,
	reason = "Nonzero groups and 65 fixtures with at most five wires"
)]
fn smaller_callers_stop_at_the_exact_mixed_amplitude_limit_and_recover() -> Result<()> {
	if !supervise(
		"replay::columns::smaller_callers_stop_at_the_exact_mixed_amplitude_limit_and_recover",
		&[1, 2, 4],
	)? {
		return Ok(());
	}
	let (rank, ranks, original, intermediate, refused) =
		run(Placement::World, Limits::default(), |job| {
			let mut original = Comparisons::default();
			let mut intermediate = Comparisons::default();
			let mut refused = 0_usize;
			for (index, case) in routines::cases().enumerate() {
				let width = case
					.routines
					.last()
					.ok_or(Error::Value("missing entry"))?
					.width;
				if width == 3 {
					// The phase caller already ran at its original width above.
					continue;
				}
				// The one-target X needs two amplitudes. The general dense
				// child has three embedded controls and therefore needs 16.
				let required = if width == 2 { 2 } else { 16 };
				for low in 0..=usize::from(width == 4) {
					let local = (1_usize << (width + low)) / job.ranks();
					if local < required {
						refuse_and_recover(job, &case, width + low, low, local)?;
						refused += 1;
					} else if low == 0 {
						original.compare(job, index, &case, width, low)?;
					} else {
						intermediate.compare(job, index, &case, width, low)?;
					}
				}
			}
			Ok((job.rank(), job.ranks(), original, intermediate, refused))
		})?
		.or_fail()?;
	assert_rank_count(i32::try_from(ranks)?)?;
	let expected = match ranks {
		1 => ((516, 33), (1024, 64), 0),
		2 => ((4, 1), (1024, 64), 32),
		4 => ((0, 0), (0, 0), 65),
		_ => return fail!("unexpected rank count {ranks}"),
	};
	println!("smaller callers {rank}/{ranks} {original:?} {intermediate:?} {refused} refusals");
	verify_eq!(
		(
			(original.columns, original.superpositions),
			(intermediate.columns, intermediate.superpositions),
			refused
		),
		expected
	)
}

// One signed profile serves two visits with different arguments, direction
// and wire order. On the opposite control the inverse cancels exactly in
// the ideal circuit. Neither profile may initialise the incoming state.
fn bound_pairs() -> crate::Result<(super::Invocation, super::PreparedDispatch)> {
	use super::invoke;
	use crate::{Angle, Gate, LanguageError, QuantumRegionBuilder, Routine, Unitary};
	use quest_compile::language::semantic::CompileLimits;

	let mut region = QuantumRegionBuilder::new(2, 0)?;
	let phase = Angle::parameter(region.parameter("theta")?)?;
	region.global_phase(phase, &[])?;
	let a = region.qubit(0)?;
	let b = region.qubit(1)?;
	region.gate(Gate::H, &[a], &[])?;
	region.gate(Gate::X, &[a], &[])?;
	region.gate(Gate::Z, &[b], &[])?;
	let pair = Routine::<Unitary>::from_region(&region.finish()?, CompileLimits::default())
		.map_err(LanguageError::from)?;
	publication(invoke! {
		routine pair(theta)[2] = ${pair};
		qubit[3] q;
		ctrl @ pair(1.0) q[2], q[0], q[1];
		ctrl @ inv @ pair(0.25) q[2], q[1], q[0];
		negctrl @ pair(0.5) q[2], q[0], q[1];
		negctrl @ inv @ pair(0.5) q[2], q[0], q[1];
	}?)
}

#[gtest]
#[expect(
	clippy::arithmetic_side_effects,
	reason = "Small normalized amplitudes"
)]
fn shared_pairs_rebind_angles_and_wires_and_cancel_on_the_other_control() -> Result<()> {
	if !supervise(
		"replay::columns::shared_pairs_rebind_angles_and_wires_and_cancel_on_the_other_control",
		&[1, 2, 4],
	)? {
		return Ok(());
	}
	// For a set control the two factors are ZXH and HXZ, both
	// [[1,-1],[-1,-1]] / sqrt(2). The remaining phase is exp(0.75 i).
	let mut expected: Vec<Vec<C>> = (0_usize..8)
		.map(|col| {
			(0_usize..8)
				.map(|row| {
					if col < 4 || row < 4 {
						return if col == row { C::ONE } else { C::ZERO };
					}
					let factor = C::from_polar(0.5, 0.75);
					if matches!((row | col) & 3, 1 | 2) {
						-factor
					} else {
						factor
					}
				})
				.collect()
		})
		.collect();
	let mut input = [C::ZERO; 8];
	input[1] = C::new(0.5, 0.);
	input[2] = C::new(0., 0.5);
	input[5] = C::new(0.5, 0.);
	input[7] = C::new(0., -0.5);
	expected.push(routines::apply(&expected, &input));
	let (ranks, profiles, samples) = run(Placement::World, Limits::default(), |job| {
		let mut state = job.state_vector(3)?;
		let plan = job.prepare_coherent(&state, bound_pairs)?;
		let mut samples = Vec::new();
		for index in 0..8 {
			state.basis(index)?;
			samples.push((plan.run(&mut state)?, state.column()?));
		}
		state.superposition(&input)?;
		samples.push((plan.run(&mut state)?, state.column()?));
		Ok((job.ranks(), plan.prepared_routine_profiles(), samples))
	})?
	.or_fail()?;
	assert_rank_count(i32::try_from(ranks)?)?;
	verify_eq!(profiles, 2)?;
	let (outputs, actual): (Vec<_>, Vec<_>) = samples.into_iter().unzip();
	// Each invocation has three indices, a literal, a call, a routine
	// entry, four checks and four gates, including the controlled phase.
	for output in outputs {
		verify_eq!(
			output,
			super::RunOutput {
				outputs: std::collections::BTreeMap::new(),
				allocated_qubits: 3,
				completed_measurements: 0,
				completed_resets: 0,
				steps: 4 + 4 * 14,
			}
		)?;
	}
	routines::compare(&expected, &actual, TOLERANCE)
}
