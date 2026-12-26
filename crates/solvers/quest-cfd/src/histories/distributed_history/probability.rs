//! Probability-weighted diagonal reductions; a child module of distributed history.
#![allow(
	clippy::arithmetic_side_effects,
	clippy::indexing_slicing,
	clippy::suboptimal_flops,
	reason = "Checked counts, finite scalar reductions and admitted fixed-size protocol frames"
)]
use super::{HistoryStep, PreparedHistoryInverse, capacity, common, native, plus, times};
use crate::{
	CfdError,
	readout::coordinate_values::{
		CoordinateObservable, DataIdentity, FNV1A_START, ObservableDeclaration, QueryCosts,
		count_word, fnv1a,
	},
	readout::probability_observation::{DiagonalRange, HistoryProjection, SamplingPlan},
	stage,
};
use quest::collective::{CollectiveRegister, Operation};
use quest_qsvt::replay::TransformStep;
/// Budgets for one readout, the observable's declared costs included; parent rank/node caps also
/// apply.
#[derive(Clone, Copy, Debug)]
pub struct ProbabilityReadoutLimits {
	pub chunk_amplitudes: usize,
	pub max_work: usize,
	pub max_transport_bytes: usize,
	pub max_bytes: usize,
}
impl Default for ProbabilityReadoutLimits {
	fn default() -> Self {
		Self {
			chunk_amplitudes: 256,
			max_work: 100_000_000,
			max_transport_bytes: 100_000_000,
			max_bytes: 64 * 1024 * 1024,
		}
	}
}
/// Which nodes to read, within which budgets. Every rank must pass the same.
#[derive(Clone, Copy, Debug)]
pub struct ProbabilityReadoutRequest {
	pub projection: HistoryProjection,
	pub limits: ProbabilityReadoutLimits,
}
/// Conservative global scalar-work/transport bounds and additional rank payload.
#[derive(Clone, Copy, Debug, serde::Serialize)]
pub struct ProbabilityReadoutResources {
	pub amplitude_passes: usize,
	pub observable_queries_bound: usize,
	pub work_bound: usize,
	pub transport_byte_bound: usize,
	pub local_extra_bytes: usize,
	pub maximum_rank_envelope_bytes: usize,
}
/// Exact simulator reductions in binary64; none of these values certify a shot probability.
#[derive(Clone, Copy, Debug, serde::Serialize)]
pub struct ProbabilityObservation {
	/// Squared norm of the whole register; retained to expose normalization drift.
	pub total_probability_mass: f64,
	/// Born probabilities normalized by the whole-register squared norm.
	pub inverse_success_probability: f64,
	pub selected_probability: f64,
	pub selected_probability_given_inverse: Option<f64>,
	/// Unnormalized selected mass and diagonal moments before physical rescaling.
	pub selected_probability_mass: f64,
	pub weighted_first_moment: f64,
	pub weighted_second_moment: f64,
	pub conditional_expectation: Option<f64>,
	pub conditional_variance: Option<f64>,
	/// scale² times selected mass/first moment. These are not probability-normalized means.
	pub physical_selected_squared_norm: f64,
	pub physical_scaled_quadratic_functional: f64,
	pub projection: HistoryProjection,
	pub range: DiagonalRange,
	pub observable_identity: DataIdentity,
	pub resources: ProbabilityReadoutResources,
	pub readout_seconds: f64,
}
/// Repeated full-circuit cost estimate, not a measurement execution record.
#[derive(Clone, Copy, Debug, serde::Serialize)]
pub struct RepeatedSamplingCost {
	pub attempted_state_preparations: u64,
	pub attempted_inverse_applications: u64,
	pub state_preparation_elementary_gates: u64,
	pub inverse_matching_oracle_calls: u64,
	pub measured_register_bits: u64,
	pub observable_identity: DataIdentity,
	pub classical_attempt_selection_work: u64,
	pub classical_selected_sample_work: u64,
	pub quantum_measurements_executed: bool,
}
/// Sums of every rank's moments: one exchange, then a finiteness check.
fn sums(step: &mut HistoryStep<'_, '_, '_>, local: [f64; 5]) -> Result<[f64; 5], CfdError> {
	let parts =
		i32::try_from(step.ranks()).map_err(|_| CfdError::InvalidInput("probability ranks"))?;
	let result = step.exchange(|lane| {
		let mut result = [0.; 5];
		for peer in 0..parts {
			let mut packet = [0; 40];
			for (slot, x) in packet.as_chunks_mut::<8>().0.iter_mut().zip(local) {
				slot.copy_from_slice(&x.to_le_bytes());
			}
			lane.broadcast_bytes(peer, &mut packet);
			for (slot, x) in packet.as_chunks::<8>().0.iter().zip(&mut result) {
				*x += f64::from_le_bytes(*slot);
			}
		}
		Ok::<_, CfdError>(result)
	})?;
	if result.iter().all(|x| x.is_finite()) {
		Ok(result)
	} else {
		Err(CfdError::InvalidInput("probability reduction overflow"))
	}
}
/// What one readout holds beside the prepared inverse: the observable, one chunk and the report.
pub(super) fn readout_bytes(chunk: usize, observable: QueryCosts) -> Result<usize, CfdError> {
	plus(
		observable.live_bytes()?,
		plus(
			times(chunk, 32)?,
			4096 + size_of::<ProbabilityObservation>(),
		)?,
	)
}
impl PreparedHistoryInverse<'_, '_, '_> {
	/// Conditional diagonal expectations from successful logical amplitudes, in bounded chunks.
	///
	/// Generic coefficient projections do not describe a physical time. A temporal-node
	/// descriptor must match this prepared history exactly and denotes its specified
	/// one-sided nodal trace; arbitrary-time interference is not reconstructed here.
	/// The observable is queried twice at each successful logical index in that projection,
	/// including zero amplitudes, by the index within its node block. A replay digest checks
	/// that both passes read the same values, but does not prove what they mean.
	///
	/// Sampling probabilities are simulator observations only. Physical rescaling assumes
	/// the supplied register is the corresponding inverse output; this method cannot prove
	/// that state provenance. No measurement, projection or register mutation occurs.
	/// # Errors
	/// Collectively rejects incompatible metadata, an observable of another dimension or one
	/// that differs by rank, budget/observable/range failures, zero whole-state norm, replay
	/// mismatch and nonfinite moments or physical rescaling.
	#[allow(
		clippy::too_many_lines,
		reason = "Keep two admitted read passes and collective failure ordering visible"
	)]
	pub fn reduce_probability_observable(
		&self,
		state: &CollectiveRegister<'_, '_, '_>,
		request: ProbabilityReadoutRequest,
		observable: &(impl CoordinateObservable + ?Sized),
	) -> Result<ProbabilityObservation, CfdError> {
		let started = std::time::Instant::now();
		let env = self.environment;
		let limits = request.limits;
		self.admit_register(Operation::HistoryRegister, state)?;
		let local = state.deployment().local_amplitudes();
		let chunk = limits.chunk_amplitudes.min(local);
		let (declared, resources) = stage(env, Operation::ProbabilityAdmit, |step| {
			let parts = step.ranks();
			request.projection.admit(&self.layout)?;
			let declared =
				ObservableDeclaration::admit(observable, self.layout.configuration_dimension())?;
			common(
				step,
				&[
					count_word(local),
					count_word(chunk),
					count_word(limits.max_work),
					count_word(limits.max_transport_bytes),
					count_word(limits.max_bytes),
				],
			);
			common(step, &request.projection.words());
			common(step, &declared.words());
			if chunk == 0 {
				return Err(CfdError::InvalidInput("probability readout chunk"));
			}
			let chunks = local.div_ceil(chunk);
			let control = times(times(parts, parts)?, plus(8192, times(chunks, 2048)?)?)?;
			let global = times(local, parts)?;
			let observable_queries_bound = times(self.header.rows, 2)?;
			let work_bound = plus(
				plus(
					times(times(global, 2)?, 128)?,
					times(observable_queries_bound, declared.costs.query_work)?,
				)?,
				control,
			)?;
			let local_extra_bytes = readout_bytes(chunk, declared.costs)?;
			if work_bound > limits.max_work
				|| control > limits.max_transport_bytes
				|| local_extra_bytes > limits.max_bytes
			{
				return Err(CfdError::InvalidInput("probability readout budget"));
			}
			let maximum_rank_envelope_bytes = capacity(
				step,
				env,
				plus(self.external_bytes, local_extra_bytes),
				&self.limits,
			)?;
			Ok((
				declared,
				ProbabilityReadoutResources {
					amplitude_passes: 2,
					observable_queries_bound,
					work_bound,
					transport_byte_bound: control,
					local_extra_bytes,
					maximum_rank_envelope_bytes,
				},
			))
		})?;
		let _reservation = env
			.reserve_external_bytes(resources.local_extra_bytes)
			.map_err(native)?;
		let start = times(state.deployment().rank(), local)?;
		let mut first_hash = 0;
		let mut global = [0.; 5];
		let mut variance = 0.;
		for pass in 0..2 {
			let mut own = [0.; 5];
			let mut digest = FNV1A_START;
			let mean = if global[2] > 0. {
				global[3] / global[2]
			} else {
				0.
			};
			for offset in (0..local).step_by(chunk) {
				let values = state
					.read_local_amplitudes(offset, (local - offset).min(chunk))
					.map_err(native)?;
				stage(env, Operation::ProbabilityChunk, |_| {
					for (index, z) in values.iter().enumerate() {
						let mass = z.norm_sqr();
						let physical = plus(start, plus(offset, index)?)?;
						if pass == 0 {
							own[0] += mass;
						}
						let logical = physical / 2;
						if physical % 2 == 0 && logical < self.header.rows {
							if pass == 0 {
								own[1] += mass;
							}
							let Some(coordinate) = request
								.projection
								.configuration_index(&self.layout, logical)?
							else {
								continue;
							};
							let selected = declared.value(observable, coordinate)?;
							for word in [
								count_word(logical),
								u64::from(selected.is_some()),
								selected.unwrap_or_default().to_bits(),
							] {
								digest = fnv1a(digest, word);
							}
							if let Some(value) = selected {
								if pass == 0 {
									own[2] += mass;
									own[3] += mass * value;
									own[4] += mass * (value * value);
								} else {
									let centered = value - mean;
									own[0] += mass * (centered * centered);
								}
							}
						}
					}
					if own.iter().any(|x| !x.is_finite()) {
						return Err(CfdError::InvalidInput("probability moments overflow"));
					}
					Ok(())
				})?;
			}
			if pass == 0 {
				first_hash = digest;
				global = stage(env, Operation::ProbabilitySums, |step| sums(step, own))?;
			} else {
				variance = stage(env, Operation::ProbabilityReplay, |step| {
					if first_hash != digest {
						return Err(CfdError::InvalidInput(
							"probability observable changed between passes",
						));
					}
					let variance = sums(step, own)?[0];
					let scale = self.report.physical_rescaling;
					let scaled_norm = global[2] * scale * scale;
					let scaled_functional = global[3] * scale * scale;
					let expectation = (global[2] > 0.).then(|| global[3] / global[2]);
					let conditional_variance = (global[2] > 0.).then(|| variance / global[2]);
					if global[0] <= 0.
						|| ![scaled_norm, scaled_functional]
							.iter()
							.all(|x| x.is_finite())
						|| expectation.is_some_and(|x| !x.is_finite())
						|| conditional_variance.is_some_and(|x| !x.is_finite())
					{
						return Err(CfdError::InvalidInput(
							"probability normalization or physical scaling overflow",
						));
					}
					Ok(variance)
				})?;
			}
		}
		let scale = self.report.physical_rescaling;
		let scaled_norm = global[2] * scale * scale;
		let scaled_functional = global[3] * scale * scale;
		let expectation = (global[2] > 0.).then(|| global[3] / global[2]);
		let conditional_variance = (global[2] > 0.).then(|| variance / global[2]);
		Ok(ProbabilityObservation {
			total_probability_mass: global[0],
			inverse_success_probability: global[1] / global[0],
			selected_probability: global[2] / global[0],
			selected_probability_given_inverse: (global[1] > 0.).then(|| global[2] / global[1]),
			selected_probability_mass: global[2],
			weighted_first_moment: global[3],
			weighted_second_moment: global[4],
			conditional_expectation: expectation,
			conditional_variance,
			physical_selected_squared_norm: scaled_norm,
			physical_scaled_quadratic_functional: scaled_functional,
			projection: request.projection,
			range: declared.range,
			observable_identity: declared.identity,
			resources,
			readout_seconds: started.elapsed().as_secs_f64(),
		})
	}
	/// Count fresh coherent preparation and complete inverse repetitions for a sampling plan.
	/// The pure planner's caller probability/range premises and i.i.d. contract still apply.
	/// This does not bind or verify those premises to this source. Every attempt measures flags,
	/// and is charged [`SHOT_DECODE_WORK`](crate::readout::probability_observation::SHOT_DECODE_WORK) and
	/// the observable's selection work. The first N selected outcomes are charged its whole
	/// query work.
	/// # Errors
	/// Rejects an observable of another dimension and integer overflow.
	pub fn sampling_cost(
		&self,
		plan: &SamplingPlan<'_>,
		observable: &(impl CoordinateObservable + ?Sized),
	) -> Result<RepeatedSamplingCost, CfdError> {
		let declared =
			ObservableDeclaration::admit(observable, self.layout.configuration_dimension())?;
		let [attempt_work, selected_work] = plan.classical_work(&declared)?;
		let mut queries = 0;
		self.transform
			.schedule()
			.visit_steps(false, |step| -> Result<(), CfdError> {
				if matches!(step, TransformStep::Oracle { .. }) {
					queries = plus(queries, 1)?;
				}
				Ok(())
			})?;
		let cv = |x| u64::try_from(x).map_err(|_| CfdError::InvalidInput("sampling cost count"));
		let mul = |a: u64, b: u64| {
			a.checked_mul(b)
				.ok_or(CfdError::InvalidInput("sampling cost overflow"))
		};
		Ok(RepeatedSamplingCost {
			attempted_state_preparations: plan.attempted_shots,
			attempted_inverse_applications: plan.attempted_shots,
			state_preparation_elementary_gates: mul(
				plan.attempted_shots,
				cv(self.report.rhs_preparation.elementary_gates)?,
			)?,
			inverse_matching_oracle_calls: mul(plan.attempted_shots, cv(queries)?)?,
			measured_register_bits: mul(plan.attempted_shots, cv(self.report.qubits)?)?,
			observable_identity: declared.identity,
			classical_attempt_selection_work: attempt_work,
			classical_selected_sample_work: selected_work,
			quantum_measurements_executed: false,
		})
	}
}
