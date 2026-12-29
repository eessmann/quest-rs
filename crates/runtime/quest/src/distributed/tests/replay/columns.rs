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
fn on_each_rank<T>(job: &Job<'_>, check: impl FnOnce() -> Result<T>) -> crate::Result<T> {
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
	fn superposition(&mut self, input: &[C]) -> crate::Result<()> {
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
	fn column(&self) -> crate::Result<Vec<C>> {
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
