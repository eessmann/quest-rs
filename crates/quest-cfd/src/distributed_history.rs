//! Streamed collective causal-history inverse with bounded scalar readout.
//!
//! No complete history, RHS, gate stream or state is collected. Spectral and
//! floating-point execution premises remain distinct from QSP certificates.
#![allow(
	clippy::arithmetic_side_effects,
	clippy::indexing_slicing,
	clippy::suboptimal_flops,
	reason = "Checked dimensions, stage envelopes, fixed scalar packets and bounded local chunks"
)]
use crate::{
	CfdError,
	coordinate_values::{
		AmplitudeRecipe, CoordinateObservable, DataIdentity, ObservableDeclaration, admit_recipe,
	},
	probability_observation::HistoryProjection,
	stage,
	stream_history::{HistoryRowDynamics, TemporalHistoryRecipe},
	temporal_layout::TemporalLayout,
};
use quest::qsvt::{
	amplitude_preparation::{
		DistributedPreparationLimits, DistributedPreparationResources, PreparationOutcome,
		PreparedAmplitudes,
	},
	matching::preprocess::{ProducerLimits, ProducerStatistics, produce_matching},
	matching_transform::collective::PreparedMatchingTransform,
};
use quest::{
	Complex64, QubitCount,
	collective::{CollectiveEnvironment, CollectiveRegister, ExecutionContext, Operation, Step},
};
type HistoryStep<'s, 'comm, 'runtime> = Step<'s, CollectiveEnvironment<'comm, 'runtime>>;
use quest_qsvt::reciprocal::{ReciprocalPolynomial, SpectralBounds, SpectralEvidence};
use quest_qsvt::replay_transform::MatchingSchedule;
use quest_qsvt::{MatchingHeader, NumericalPolicy, StandardConvention};

#[path = "distributed_probability.rs"]
mod probability;
pub use probability::{
	ProbabilityObservation, ProbabilityReadoutLimits, ProbabilityReadoutRequest,
	ProbabilityReadoutResources, RepeatedSamplingCost,
};

#[path = "distributed_temporal_observation.rs"]
mod temporal_observation;
pub use temporal_observation::{
	TemporalObservation, TemporalReadoutLimits, TemporalReadoutResources,
};

#[cfg(test)]
#[path = "distributed_history_factory_tests.rs"]
mod factory_tests;

/// Stage budgets. The initial recipe and each readout's observable declare their own costs, and
/// node limits come from the environment's `NodePlacement`.
#[derive(Clone, Debug)]
pub struct DistributedHistoryLimits {
	pub max_local_bytes: usize,
	pub max_rhs_query_work: usize,
	pub max_degree: usize,
	pub approximation_tolerance: f64,
	pub max_synthesis_bytes: usize,
	pub synthesis: quest_qsp::Policy,
	pub certification: Option<quest_qsp::certification::CertificationPolicy>,
	pub producer: ProducerLimits,
	pub preparation: DistributedPreparationLimits,
	pub readout_chunk_amplitudes: usize,
	/// Budget for one linear readout on one rank.
	pub max_readout_work: usize,
	/// An explicitly supplied uniform amplitude error premise, never certified here.
	pub execution_amplitude_error: Option<f64>,
}
impl Default for DistributedHistoryLimits {
	fn default() -> Self {
		Self {
			max_local_bytes: 512 * 1024 * 1024,
			max_rhs_query_work: 100_000_000,
			max_degree: 2047,
			approximation_tolerance: 1e-5,
			max_synthesis_bytes: 32 * 1024 * 1024,
			synthesis: quest_qsp::Policy::default(),
			certification: Some(quest_qsp::certification::CertificationPolicy {
				max_bytes: 32 * 1024 * 1024,
				..Default::default()
			}),
			producer: ProducerLimits::default(),
			preparation: DistributedPreparationLimits::default(),
			readout_chunk_amplitudes: 256,
			max_readout_work: 100_000_000,
			execution_amplitude_error: None,
		}
	}
}
/// Per-rank wall times for completed stages, including their collective waiting.
/// These observations are not critical-path, throughput or RSS measurements.
#[derive(Clone, Copy, Debug, Default)]
pub struct DistributedHistoryTimings {
	pub rhs_compilation_seconds: f64,
	pub streamed_preprocessing_seconds: f64,
	pub reciprocal_construction_seconds: f64,
	pub phase_synthesis_seconds: f64,
	pub projector_certification_seconds: f64,
	pub native_preparation_seconds: f64,
	pub rhs_initialization_seconds: f64,
	pub last_inverse_seconds: f64,
	pub cumulative_inverse_seconds: f64,
	pub completed_inverse_replays: usize,
}
/// Scalar evidence and explicit per-rank application-cost receipts.
#[derive(Debug)]
pub struct DistributedInverseReport {
	pub history_dimension: usize,
	pub qubits: usize,
	pub polynomial_degree: usize,
	pub alpha: f64,
	pub spectral_lower: f64,
	pub spectral_upper: f64,
	pub spectral_evidence: SpectralEvidence,
	pub reciprocal_scale: f64,
	pub approximation_error_bound: f64,
	pub projector_response_bound: Option<f64>,
	pub conditional_relative_residual_bound: Option<f64>,
	pub execution_amplitude_error_premise: Option<f64>,
	pub conversion_roundoff_estimate: f64,
	pub rhs_norm: f64,
	pub physical_rescaling: f64,
	pub producer: ProducerStatistics,
	pub rhs_preparation: DistributedPreparationResources,
	/// Charged full cap while the opaque frozen candidate lives, not measured RSS.
	pub synthesis_byte_envelope: usize,
	pub certificate_byte_envelope: usize,
	pub managed_external_retained_bytes: usize,
	pub managed_local_peak_bytes: usize,
	pub source_identity: u64,
	pub initial_identity: DataIdentity,
	pub timings: DistributedHistoryTimings,
}
/// Zero RHS returns before matching production, polynomial synthesis or quantum mutation.
#[allow(
	clippy::large_enum_variant,
	reason = "Returning admitted owners by value avoids an infallible extra allocation"
)]
pub enum DistributedHistoryOutcome<'env, 'comm, 'runtime> {
	ZeroRhs {
		history_dimension: usize,
		source_identity: u64,
		initial_identity: DataIdentity,
	},
	Prepared(PreparedHistoryInverse<'env, 'comm, 'runtime>),
}
/// Reusable native whole-unitary schedule and disjoint coherent RHS tables.
pub struct PreparedHistoryInverse<'env, 'comm, 'runtime> {
	layout: TemporalLayout,
	environment: &'env CollectiveEnvironment<'comm, 'runtime>,
	transform: PreparedMatchingTransform<'env, 'comm, 'runtime>,
	rhs: PreparedAmplitudes<'env, 'comm, 'runtime>,
	header: MatchingHeader,
	count: QubitCount,
	report: DistributedInverseReport,
	limits: DistributedHistoryLimits,
	external_bytes: usize,
	_source_reservation: quest::collective::CollectiveReservation<'env>,
	_owner_reservation: quest::collective::CollectiveReservation<'env>,
}
/// Successful mass, selected time/degree mass, and unnormalized physical observable.
#[derive(Clone, Copy, Debug)]
pub struct HistoryObservableReduction {
	pub total_probability: f64,
	pub inverse_success_probability: f64,
	pub selected_probability: f64,
	pub conditional_selected_fraction: Option<f64>,
	pub physical_selected_squared_norm: f64,
	pub physical_linear_observable: Complex64,
	pub observable_identity: DataIdentity,
	pub readout_seconds: f64,
}
fn native(error: quest::Error) -> CfdError {
	crate::from_quest(error)
}
fn qsvt(error: quest::qsvt::Error) -> CfdError {
	match error {
		quest::qsvt::Error::Runtime(error) => crate::from_quest(error),
		other => CfdError::Unsupported(format!("collective history runtime: {other}")),
	}
}
fn message(error: impl std::fmt::Display) -> CfdError {
	CfdError::Unsupported(format!("collective history runtime: {error}"))
}
fn plus(a: usize, b: usize) -> Result<usize, CfdError> {
	a.checked_add(b)
		.ok_or(CfdError::InvalidInput("distributed history count overflow"))
}
fn times(a: usize, b: usize) -> Result<usize, CfdError> {
	a.checked_mul(b)
		.ok_or(CfdError::InvalidInput("distributed history count overflow"))
}
/// These words are a common input: every rank must pass the same.
fn common(step: &mut HistoryStep<'_, '_, '_>, words: &[u64]) {
	step.require_equal_with(|sink| {
		for word in words {
			sink.write_bytes(&word.to_le_bytes());
		}
	});
}
/// The most loaded rank's live bytes must fit one rank's and one node's budget.
fn capacity(
	step: &mut HistoryStep<'_, '_, '_>,
	env: &CollectiveEnvironment<'_, '_>,
	external: Result<usize, CfdError>,
	l: &DistributedHistoryLimits,
) -> Result<usize, CfdError> {
	let own = plus(env.view().memory_budget().bytes(), external?)?;
	let (per_node, node_budget) = crate::node_limits(env, step.ranks());
	let maximum = step.agree_max(own)?;
	if maximum > l.max_local_bytes || times(maximum, per_node)? > node_budget {
		return Err(CfdError::InvalidInput(
			"distributed history live rank/node capacity",
		));
	}
	Ok(maximum)
}
const fn evidence_bytes(e: &SpectralEvidence) -> usize {
	match e {
		SpectralEvidence::Analytic { description }
		| SpectralEvidence::DenseReference { description, .. }
		| SpectralEvidence::CallerPremise { description } => description.capacity(),
	}
}
const fn policy(bytes: usize) -> NumericalPolicy {
	NumericalPolicy { max_bytes: bytes }
}
/// Prepare a direct odd SVT inverse of H through a streamed encoding of H adjoint.
///
/// The initial recipe covers one node block: the history's configuration dimension, not its whole
/// dimension. It is admitted at its own declared costs. Every rank calls in the same order with
/// the same recipe, and spectral evidence is a caller premise. Errors agree before the next
/// collective construction stage.
/// # Errors
/// Rejects malformed common metadata, an initial recipe of another dimension or one that differs
/// by rank, recipe/row errors, work/storage/node limits, inadequate reciprocal/QSP evidence,
/// native deployment or preparation admission.
pub fn prepare_history_inverse<'env, 'comm, 'runtime, D: HistoryRowDynamics>(
	env: &'env CollectiveEnvironment<'comm, 'runtime>,
	recipe: &TemporalHistoryRecipe<'_, D>,
	initial: &(impl AmplitudeRecipe + ?Sized),
	spectrum: &SpectralBounds,
	l: DistributedHistoryLimits,
) -> Result<DistributedHistoryOutcome<'env, 'comm, 'runtime>, CfdError> {
	prepare_history_inverse_from_factory(env, recipe, initial, spectrum, l, |range| {
		Ok(recipe.rows(range)?.map(|entry| {
			entry.map_err(|_| quest_numerics::Error::Length("history row recipe failed"))
		}))
	})
}

/// Internal source-construction boundary after nonzero coherent RHS preparation.
///
/// Every rank invokes the factory once at the same stage, then agrees its result.
/// A factory may execute an agreed collective construction protocol; it must admit
/// and guard its additional live resources and agree recoverable failures internally.
/// The returned iterator must perform no MPI calls and yields original H entries.
/// This backend alone conjugate-transposes them, preserving input ordinals.
/// Factory-only resources are not inferred from the temporal recipe declaration.
/// A zero RHS returns before invoking the factory or performing sparse construction.
#[allow(
	clippy::too_many_lines,
	reason = "One staged ownership transaction keeps collective admission and temporary envelopes explicit"
)]
pub(crate) fn prepare_history_inverse_from_factory<'env, 'comm, 'runtime, D, F, I>(
	env: &'env CollectiveEnvironment<'comm, 'runtime>,
	recipe: &TemporalHistoryRecipe<'_, D>,
	initial: &(impl AmplitudeRecipe + ?Sized),
	spectrum: &SpectralBounds,
	mut l: DistributedHistoryLimits,
	source_factory: F,
) -> Result<DistributedHistoryOutcome<'env, 'comm, 'runtime>, CfdError>
where
	D: HistoryRowDynamics,
	F: FnOnce(std::ops::Range<usize>) -> Result<I, CfdError>,
	I: Iterator<Item = quest_numerics::Result<quest_numerics::sparse_stream::SparseEntry>>,
{
	let mut timings = DistributedHistoryTimings::default();
	let n = recipe.dimension();
	let (recipe_bytes, mut peak, initial_identity, start, end) =
		stage(env, Operation::HistoryAdmit, |step| {
			let initial_costs = admit_recipe(initial, recipe.layout().configuration_dimension())?;
			let initial_identity = initial.identity();
			let recipe_words = recipe.agreement_words()?;
			common(step, &recipe_words);
			let parts = step.ranks();
			let rank = step.rank();
			common(
				step,
				&[
					u64::try_from(n).map_err(|_| CfdError::InvalidInput("history width"))?,
					l.approximation_tolerance.to_bits(),
					spectrum.lower().to_bits(),
					spectrum.upper().to_bits(),
					u64::try_from(l.max_local_bytes)
						.map_err(|_| CfdError::InvalidInput("history bytes"))?,
					u64::try_from(l.max_degree)
						.map_err(|_| CfdError::InvalidInput("history degree"))?,
					u64::try_from(l.readout_chunk_amplitudes)
						.map_err(|_| CfdError::InvalidInput("history readout"))?,
					u64::from(l.certification.is_some()),
					initial_identity.get(),
				],
			);
			let recipe_bytes = plus(
				recipe.resources().peak_managed_bytes,
				plus(
					initial_costs.retained_bytes,
					plus(spectrum.retained_bytes()?, 8192)?,
				)?,
			)?;
			let peak = capacity(step, env, plus(recipe_bytes, initial_costs.query_bytes), &l)?;
			if l.readout_chunk_amplitudes == 0
				|| l.max_synthesis_bytes == 0
				|| l.execution_amplitude_error
					.is_some_and(|e| !e.is_finite() || e < 0.)
			{
				return Err(CfdError::InvalidInput(
					"distributed history numerical/readout limits",
				));
			}
			let padded = n
				.checked_next_power_of_two()
				.ok_or(CfdError::InvalidInput("history padding"))?;
			let extent = padded
				.checked_div(parts)
				.ok_or(CfdError::InvalidInput("history extent"))?;
			let calls = n.saturating_sub(times(rank, extent)?).min(extent);
			if times(
				calls,
				plus(
					recipe.resources().maximum_work_per_row,
					initial_costs.query_work,
				)?,
			)? > l.max_rhs_query_work
			{
				return Err(CfdError::InvalidInput("distributed RHS scalar query work"));
			}
			let start = times(rank, n)? / parts;
			let end = times(plus(rank, 1)?, n)? / parts;
			Ok((recipe_bytes, peak, initial_identity, start, end))
		})?;
	let native_cap = env.view().memory_budget().bytes();
	l.preparation.max_local_bytes = l.preparation.max_local_bytes.min(native_cap);
	let source_reservation = env.reserve_external_bytes(recipe_bytes).map_err(native)?;
	let started = std::time::Instant::now();
	let rhs = match env
		.prepare_amplitudes_from_fn(n, l.preparation, |index| {
			recipe
				.rhs_value(index, |coordinate| initial.amplitude(coordinate))
				.map_err(|_| quest::Error::Value("history scalar RHS recipe"))
		})
		.map_err(native)?
	{
		PreparationOutcome::Zero { source_identity } => {
			return Ok(DistributedHistoryOutcome::ZeroRhs {
				history_dimension: n,
				source_identity,
				initial_identity,
			});
		}
		PreparationOutcome::Prepared(p) => p,
	};
	timings.rhs_compilation_seconds = started.elapsed().as_secs_f64();
	let started = std::time::Instant::now();
	let rhs_resources = rhs.resources();
	// The factory may run its own collective steps; its result is this rank's vote.
	let rows = source_factory(start..end);
	let (mut rows, remaining) = stage(env, Operation::HistorySource, |step| {
		let rows = rows?;
		let recipe_peak = capacity(step, env, Ok(recipe_bytes), &l)?;
		let remaining = l
			.max_local_bytes
			.checked_sub(recipe_peak)
			.ok_or(CfdError::InvalidInput("history producer remaining bytes"))?;
		l.producer.max_bytes = l.producer.max_bytes.min(remaining);
		peak = peak.max(capacity(
			step,
			env,
			plus(recipe_bytes, l.producer.max_bytes),
			&l,
		)?);
		Ok((rows, remaining))
	})?;
	let entries = std::iter::from_fn(move || match rows.next() {
		Some(Ok(mut entry)) => {
			std::mem::swap(&mut entry.row, &mut entry.column);
			entry.value = entry.value.conj();
			Some(Ok(entry))
		}
		Some(Err(_)) => Some(Err(quest_numerics::Error::Length(
			"history row recipe failed",
		))),
		None => None,
	});
	let owned_source =
		produce_matching(env.communicator(), n, n, entries, l.producer.clone()).map_err(qsvt)?;
	let (shard, reverse, producer) = owned_source.into_parts();
	drop(reverse);
	timings.streamed_preprocessing_seconds = started.elapsed().as_secs_f64();
	let header = shard.header();
	let (source_bytes, schedule, count, report, targets) =
		stage(env, Operation::HistoryPolynomial, |step| {
			let started = std::time::Instant::now();
			let source_bytes = plus(recipe_bytes, shard.storage_bytes()?)?;
			let source_peak = capacity(step, env, Ok(source_bytes), &l)?;
			peak = peak.max(source_peak);
			let polynomial_room = l
				.max_local_bytes
				.checked_sub(source_peak)
				.ok_or(CfdError::InvalidInput("history polynomial remaining bytes"))?;
			let polynomial = ReciprocalPolynomial::geometric(
				spectrum,
				header.alpha,
				l.approximation_tolerance,
				l.max_degree,
				policy(polynomial_room),
			)?;
			timings.reciprocal_construction_seconds = started.elapsed().as_secs_f64();
			let retained = plus(source_bytes, polynomial.retained_bytes()?)?;
			let cert_cap = l.certification.map_or(0, |p| p.max_bytes);
			let scalar_envelope = plus(l.max_synthesis_bytes, times(cert_cap, 2)?)?;
			peak = peak.max(capacity(step, env, plus(retained, scalar_envelope), &l)?);
			l.synthesis.limits.resources.max_peak_bytes = l
				.synthesis
				.limits
				.resources
				.max_peak_bytes
				.min(l.max_synthesis_bytes);
			let started = std::time::Instant::now();
			let candidate = polynomial.synthesize(l.synthesis)?;
			timings.phase_synthesis_seconds = started.elapsed().as_secs_f64();
			let started = std::time::Instant::now();
			let (phases, readout, bound, conversion) = if let Some(cp) = l.certification {
				let certified = quest_qsp::certification::CertificationBuilder::new()
					.candidate(candidate)
					.policy(cp)
					.and_then(quest_qsp::certification::CertificationBuilder::certify)
					.map_err(message)?;
				let projector = certified.certify_projector_phases(cp).map_err(message)?;
				peak = peak.max(capacity(
					step,
					env,
					(|| {
						plus(
							retained,
							plus(scalar_envelope, times(projector.values().len(), 8)?)?,
						)
					})(),
					&l,
				)?);
				let mut phases = Vec::new();
				phases
					.try_reserve_exact(projector.values().len())
					.map_err(|_| CfdError::InvalidInput("history phase allocation"))?;
				phases.extend_from_slice(projector.values());
				(
					phases,
					projector.readout_phase(),
					Some(projector.response_bound().upper_f64()),
					0.0,
				)
			} else {
				peak = peak.max(capacity(
					step,
					env,
					(|| {
						plus(
							retained,
							plus(scalar_envelope, times(candidate.phases().len(), 16)?)?,
						)
					})(),
					&l,
				)?);
				let sequence = candidate.phase_sequence();
				let converted = quest_qsp::WxSymmetric::projector_phases(&sequence);
				let degree = sequence.degree();
				let readout = -f64::from(
					u32::try_from(degree.saturating_sub(1) % 4)
						.map_err(|_| CfdError::InvalidInput("history readout phase"))?,
				) * std::f64::consts::PI;
				let mut phases = Vec::new();
				phases
					.try_reserve_exact(converted.values().len())
					.map_err(|_| CfdError::InvalidInput("history phase allocation"))?;
				phases.extend_from_slice(converted.values());
				(phases, readout, None, converted.roundoff_estimate())
			};
			timings.projector_certification_seconds = started.elapsed().as_secs_f64();
			let schedule =
				MatchingSchedule::from_parts(header, phases, readout, policy(remaining))?;
			let degree = schedule.degree();
			let count = QubitCount::new(schedule.num_qubits()?).map_err(native)?;
			let report = DistributedInverseReport {
				history_dimension: n,
				qubits: count.get(),
				polynomial_degree: degree,
				alpha: header.alpha,
				spectral_lower: spectrum.lower(),
				spectral_upper: spectrum.upper(),
				spectral_evidence: spectrum.evidence().clone(),
				reciprocal_scale: polynomial.scale(),
				approximation_error_bound: polynomial.error_bound(),
				projector_response_bound: bound,
				conditional_relative_residual_bound: match (bound, l.execution_amplitude_error) {
					(Some(b), Some(e)) => Some(polynomial.relative_residual_bound(b, e)?),
					_ => None,
				},
				execution_amplitude_error_premise: l.execution_amplitude_error,
				conversion_roundoff_estimate: conversion,
				rhs_norm: rhs.norm(),
				physical_rescaling: polynomial.physical_rescaling(rhs.norm())?,
				producer,
				rhs_preparation: rhs_resources,
				synthesis_byte_envelope: l.max_synthesis_bytes,
				certificate_byte_envelope: times(cert_cap, 2)?,
				managed_external_retained_bytes: 0,
				managed_local_peak_bytes: peak,
				source_identity: header.source_identity,
				initial_identity,
				timings,
			};
			let mut targets = Vec::new();
			targets
				.try_reserve_exact(header.num_qubits()?)
				.map_err(|_| CfdError::InvalidInput("history target allocation"))?;
			targets.extend(0..header.num_qubits()?);
			Ok((source_bytes, schedule, count, report, targets))
		})?;
	let _ = source_bytes;
	let started = std::time::Instant::now();
	let transform = env
		.prepare_matching_transform(shard, count, targets, header.num_qubits()?, schedule)
		.map_err(qsvt)?;
	let owner_bytes = stage(env, Operation::HistoryOwner, |_| {
		plus(
			size_of::<PreparedHistoryInverse<'_, '_, '_>>(),
			plus(
				evidence_bytes(&report.spectral_evidence),
				transform.schedule().retained_bytes()?,
			)?,
		)
	})?;
	let owner_reservation = env.reserve_external_bytes(owner_bytes).map_err(native)?;
	let mut prepared = PreparedHistoryInverse {
		layout: recipe.layout(),
		environment: env,
		transform,
		rhs,
		header,
		count,
		report,
		limits: l,
		external_bytes: 0,
		_source_reservation: source_reservation,
		_owner_reservation: owner_reservation,
	};
	prepared.report.timings.native_preparation_seconds = started.elapsed().as_secs_f64();
	// The complete native cap includes owned matching/preparation tables and local state.
	let (external_bytes, live_peak) = stage(env, Operation::HistoryFinish, |step| {
		let external_bytes = plus(
			recipe_bytes,
			plus(
				size_of::<PreparedHistoryInverse<'_, '_, '_>>(),
				plus(
					evidence_bytes(&prepared.report.spectral_evidence),
					prepared.transform.schedule().retained_bytes()?,
				)?,
			)?,
		)?;
		let live_peak = capacity(step, env, Ok(external_bytes), &prepared.limits)?;
		Ok((external_bytes, live_peak))
	})?;
	prepared.external_bytes = external_bytes;
	prepared.report.managed_external_retained_bytes = prepared.external_bytes;
	prepared.report.managed_local_peak_bytes =
		prepared.report.managed_local_peak_bytes.max(live_peak);
	Ok(DistributedHistoryOutcome::Prepared(prepared))
}
impl PreparedHistoryInverse<'_, '_, '_> {
	#[must_use]
	pub const fn report(&self) -> &DistributedInverseReport {
		&self.report
	}
	/// The layout of the histories this inverse prepares; readouts reject any other.
	#[must_use]
	pub const fn layout(&self) -> TemporalLayout {
		self.layout
	}
	#[must_use]
	pub const fn qubit_count(&self) -> QubitCount {
		self.count
	}
	/// One step: the register's owner and width, live capacity, and the RHS targets.
	fn admit_register(
		&self,
		operation: Operation,
		state: &CollectiveRegister<'_, '_, '_>,
	) -> Result<[usize; 64], CfdError> {
		stage(self.environment, operation, |step| {
			if !std::ptr::eq(state.collective_environment(), self.environment)
				|| state.num_qubits() != self.count
			{
				return Err(CfdError::InvalidInput("distributed history register width"));
			}
			capacity(
				step,
				self.environment,
				Ok(self.external_bytes),
				&self.limits,
			)?;
			let mut targets = [0; 64];
			for (i, t) in targets
				.iter_mut()
				.take(self.header.system_qubits)
				.enumerate()
			{
				*t = plus(i, 1)?;
			}
			Ok(targets)
		})
	}
	/// Prepare the RHS on system bits 1..q without touching signed inactive branches.
	/// # Errors
	/// Rejects mismatched owners, widths, controls or live native/storage budgets before mutation.
	pub fn prepare_rhs(
		&mut self,
		state: &mut CollectiveRegister<'_, '_, '_>,
		control_mask: usize,
		control_value: usize,
		adjoint: bool,
	) -> Result<(), CfdError> {
		let targets = self.admit_register(Operation::HistoryRegister, state)?;
		self.rhs
			.apply(
				state,
				&targets[..self.header.system_qubits],
				control_mask,
				control_value,
				adjoint,
			)
			.map_err(native)
	}
	/// Initialize a normalized pure RHS coherently; this is an explicit state replacement.
	/// # Errors
	/// Rejects register admission before initialization; later failures abort the job.
	pub fn initialize_rhs(
		&mut self,
		state: &mut CollectiveRegister<'_, '_, '_>,
	) -> Result<(), CfdError> {
		let started = std::time::Instant::now();
		let targets = self.admit_register(Operation::HistoryRegister, state)?;
		self.rhs
			.admit_apply(state, &targets[..self.header.system_qubits], 0, 0, false)
			.map_err(native)?;
		// The reset and the replay are one native effect: preflight released its
		// temporary executor, and after the reset any failure (including a nested
		// step's rejection) is a job abort.
		let environment = self.environment;
		environment.step(Operation::HistoryInitializeRhs, &[], |step| {
			step.commit((), |(), _| {
				state.init_zero().map_err(native)?;
				self.prepare_rhs(state, 0, 0, false)
			})
		})?;
		self.report.timings.rhs_initialization_seconds = started.elapsed().as_secs_f64();
		Ok(())
	}
	/// Replay the complete inverse unitary or literal adjoint, retaining every failure/padding sector.
	/// # Errors
	/// Rejects common operation/register/storage admission or propagates native runtime failure.
	pub fn apply_inverse(
		&mut self,
		state: &mut CollectiveRegister<'_, '_, '_>,
		adjoint: bool,
	) -> Result<(), CfdError> {
		self.admit_register(Operation::HistoryRegister, state)?;
		let started = std::time::Instant::now();
		self.transform.apply(state, adjoint).map_err(qsvt)?;
		let elapsed = started.elapsed().as_secs_f64();
		self.report.timings.last_inverse_seconds = elapsed;
		self.report.timings.cumulative_inverse_seconds += elapsed;
		self.report.timings.completed_inverse_replays = self
			.report
			.timings
			.completed_inverse_replays
			.saturating_add(1);
		Ok(())
	}
	/// Reduce a linear observable over the nodes that `selection` keeps, in bounded chunks.
	///
	/// The result is `sum value_i * physical_solution_i` over the kept and selected history
	/// coordinates, without conjugation. The observable is queried at each kept coordinate's
	/// index within its node block. No projection, conditioning, solution vector or global state
	/// is constructed.
	/// # Errors
	/// Rejects a node of another layout, an observable of another dimension or one that differs by
	/// rank, readout work/storage, observable failures, values outside its range or nonfinite sums
	/// collectively.
	#[allow(
		clippy::too_many_lines,
		reason = "One bounded read/agree/reduce transaction publishes no partial observable"
	)]
	pub fn reduce_observable(
		&self,
		state: &CollectiveRegister<'_, '_, '_>,
		selection: HistoryProjection,
		observable: &(impl CoordinateObservable + ?Sized),
	) -> Result<HistoryObservableReduction, CfdError> {
		let started = std::time::Instant::now();
		let local = state.deployment().local_amplitudes();
		let chunk = self.limits.readout_chunk_amplitudes.min(local);
		let declared = stage(self.environment, Operation::HistoryReadoutAdmit, |step| {
			if !std::ptr::eq(state.collective_environment(), self.environment)
				|| state.num_qubits() != self.count
			{
				return Err(CfdError::InvalidInput("distributed history register width"));
			}
			capacity(
				step,
				self.environment,
				Ok(self.external_bytes),
				&self.limits,
			)?;
			common(
				step,
				&[
					u64::try_from(local)
						.map_err(|_| CfdError::InvalidInput("history local width"))?,
					u64::try_from(chunk).map_err(|_| CfdError::InvalidInput("history chunk"))?,
				],
			);
			selection.admit(&self.layout)?;
			let declared =
				ObservableDeclaration::admit(observable, self.layout.configuration_dimension())?;
			common(step, &selection.words());
			common(step, &declared.words());
			if times(local, plus(declared.costs.query_work, 16)?)? > self.limits.max_readout_work {
				return Err(CfdError::InvalidInput("history readout query work"));
			}
			capacity(
				step,
				self.environment,
				(|| {
					plus(
						self.external_bytes,
						plus(times(chunk, 32)?, declared.costs.live_bytes()?)?,
					)
				})(),
				&self.limits,
			)?;
			Ok(declared)
		})?;
		let start = times(state.deployment().rank(), local)?;
		let mut sums = [0.0; 5];
		for offset in (0..local).step_by(chunk) {
			let values = state
				.read_local_amplitudes(offset, (local - offset).min(chunk))
				.map_err(native)?;
			stage(self.environment, Operation::HistoryReadoutChunk, |_| {
				for (i, z) in values.iter().enumerate() {
					sums[0] += z.norm_sqr();
					let physical = plus(start, plus(offset, i)?)?;
					// Matching flag/color/response must be zero and logical padding excluded.
					let logical = physical / 2;
					if physical % 2 == 0 && logical < self.header.rows {
						sums[1] += z.norm_sqr();
						let Some(coordinate) =
							selection.configuration_index(&self.layout, logical)?
						else {
							continue;
						};
						if let Some(weight) = declared.value(observable, coordinate)? {
							sums[2] += z.norm_sqr();
							sums[3] += weight * z.re;
							sums[4] += weight * z.im;
						}
					}
				}
				if sums.iter().any(|x| !x.is_finite()) {
					return Err(CfdError::InvalidInput("nonfinite history readout"));
				}
				Ok(())
			})?;
		}
		let own = sums;
		let global = stage(self.environment, Operation::HistoryReadout, |step| {
			let parts =
				i32::try_from(step.ranks()).map_err(|_| CfdError::InvalidInput("history peer"))?;
			let global = step.exchange(|lane| {
				let mut global = [0.0; 5];
				for peer in 0..parts {
					let mut packet = [0; 40];
					for (slot, value) in packet.as_chunks_mut::<8>().0.iter_mut().zip(own) {
						slot.copy_from_slice(&value.to_le_bytes());
					}
					lane.broadcast_bytes(peer, &mut packet);
					for (slot, value) in packet.as_chunks::<8>().0.iter().zip(&mut global) {
						*value += f64::from_le_bytes(*slot);
					}
				}
				Ok::<_, CfdError>(global)
			})?;
			let scale = self.report.physical_rescaling;
			if global.iter().any(|x| !x.is_finite())
				|| !(global[2] * scale * scale).is_finite()
				|| !(global[3] * scale).is_finite()
				|| !(global[4] * scale).is_finite()
			{
				return Err(CfdError::InvalidInput("history reduction overflow"));
			}
			Ok(global)
		})?;
		let scale = self.report.physical_rescaling;
		let physical_squared_norm = global[2] * scale * scale;
		let physical_observable = Complex64::new(global[3] * scale, global[4] * scale);
		Ok(HistoryObservableReduction {
			total_probability: global[0],
			inverse_success_probability: global[1],
			selected_probability: global[2],
			conditional_selected_fraction: (global[1] > 0.).then(|| global[2] / global[1]),
			physical_selected_squared_norm: physical_squared_norm,
			physical_linear_observable: physical_observable,
			observable_identity: declared.identity,
			readout_seconds: started.elapsed().as_secs_f64(),
		})
	}
}
