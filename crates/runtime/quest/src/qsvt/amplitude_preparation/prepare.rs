//! Collective admission and Walsh butterfly compilation of amplitude shards.
use super::owner::PreparedAmplitudes;
use super::shard::{
	AmplitudeShard, DistributedPreparationLimits, Level, capacity, partition, resource_plan,
};
use super::tree;
use crate::{
	Complex64, Error, Result,
	collective::{CollectiveEnvironment, ExecutionContext, Operation},
	preparation::NumericalStamp,
	values::reserve_vec,
};

/// Zero RHS has no normalized state; this outcome owns no compiled preparation.
#[allow(
	clippy::large_enum_variant,
	reason = "The fallibly admitted owner returns by value without an additional infallible heap allocation"
)]
pub enum PreparationOutcome<'env, 'comm, 'runtime> {
	Zero { source_identity: u64 },
	Prepared(PreparedAmplitudes<'env, 'comm, 'runtime>),
}

impl<'comm, 'runtime> CollectiveEnvironment<'comm, 'runtime> {
	/// Generate only this rank's input range after collective input-storage admission.
	///
	/// Local allocation/generator failures agree before table construction. Generator
	/// work beyond its admitted invocation count is caller-owned.
	/// # Errors
	/// Rejects common metadata/capacity or any local generator/allocation failure.
	pub fn prepare_amplitudes_from_fn(
		&self,
		logical: usize,
		limits: DistributedPreparationLimits,
		value: impl FnMut(usize) -> Result<Complex64>,
	) -> Result<PreparationOutcome<'_, 'comm, 'runtime>> {
		let placement = self.node_placement();
		let shard = self.step(Operation::GenerateAmplitudeShard, &[], |step| {
			let parts = step.ranks();
			let rank = step.rank();
			for word in [logical, limits.max_local_bytes] {
				step.require_equal(
					&u64::try_from(word)
						.map_err(|_| Error::Overflow)?
						.to_le_bytes(),
				);
			}
			let dimension = logical.checked_next_power_of_two().ok_or(Error::Overflow)?;
			if self.resources.capabilities().gpu || dimension > limits.max_dimension {
				return Err(Error::Value("amplitude input creation admission"));
			}
			let (_, count) = partition(logical, dimension, rank, parts)?;
			let input_bytes = count
				.checked_mul(size_of::<Complex64>())
				.ok_or(Error::Overflow)?;
			capacity(
				step,
				&self.resources,
				input_bytes.checked_add(8192).ok_or(Error::Overflow)?,
				limits,
				placement,
			)?;
			let input_storage = self.resources.reserve(input_bytes)?;
			let shard = AmplitudeShard::from_fn(logical, rank, parts, input_bytes, value)?;
			// The next construction admission charges the consumed shard's actual capacity.
			step.commit(shard, |shard, _| {
				drop(input_storage);
				Ok::<_, Error>(shard)
			})
		})?;
		self.prepare_amplitudes(shard, limits)
	}

	/// Compile local input shards into disjoint immutable tables and bounded replay resources.
	/// Imported shard creation failures must be agreed by the caller; use
	/// `prepare_amplitudes_from_fn` for collectively admitted input generation.
	/// # Errors
	/// Collectively rejects ownership/metadata, capacities, nonfinite input and allocation failures.
	#[allow(
		clippy::too_many_lines,
		reason = "Collective construction admission remains beside each protocol phase"
	)]
	pub fn prepare_amplitudes(
		&self,
		shard: AmplitudeShard,
		limits: DistributedPreparationLimits,
	) -> Result<PreparationOutcome<'_, 'comm, 'runtime>> {
		let placement = self.node_placement();
		self.step(Operation::PrepareAmplitudes, &[], |step| {
			if self.resources.capabilities().gpu
				|| shard.rank != step.rank()
				|| shard.parts != step.ranks()
			{
				return Err(Error::Value("amplitude shard communicator/CPU ownership"));
			}
			partition(shard.logical, shard.dimension, shard.rank, shard.parts)?;
			for word in [
				shard.logical,
				shard.dimension,
				shard.parts,
				limits.max_dimension,
				limits.max_compile_work,
				limits.max_gates,
				limits.max_query_work,
				limits.max_native_dispatches,
				limits.max_transport_bytes,
				limits.max_local_bytes,
				limits.chunk_elements,
			] {
				step.require_equal(
					&u64::try_from(word)
						.map_err(|_| Error::Overflow)?
						.to_le_bytes(),
				);
			}
			let resources = resource_plan(&shard, limits)?;
			capacity(
				step,
				&self.resources,
				resources.construction_peak_bytes,
				limits,
				placement,
			)?;
			let reservation = self.resources.reserve(resources.retained_bytes)?;
			let temporary = self.resources.reserve(
				resources
					.construction_peak_bytes
					.checked_sub(resources.retained_bytes)
					.ok_or(Error::Overflow)?,
			)?;
			let qubits = usize::try_from(shard.dimension.ilog2()).map_err(|_| Error::Overflow)?;
			let mut levels = reserve_vec(qubits)?;
			for depth in 0..qubits {
				let count = Level::count(1usize << depth, shard.rank, shard.parts)?;
				levels.push(Level {
					y: tree::zeroes(count)?,
					z: tree::zeroes(count)?,
				});
			}
			let extent = shard
				.dimension
				.checked_div(shard.parts)
				.ok_or(Error::Overflow)?;
			let mass = tree::zeroes(extent.checked_mul(2).ok_or(Error::Overflow)?)?;
			let phases = tree::zeroes(extent.checked_mul(2).ok_or(Error::Overflow)?)?;
			let mut send = reserve_vec(resources.max_packet_bytes)?;
			send.resize(resources.max_packet_bytes, 0);
			let mut receive = reserve_vec(resources.max_packet_bytes)?;
			receive.resize(resources.max_packet_bytes, 0);
			let stamp =
				NumericalStamp::any_width(&self.resources, &self.resources.preparation_inputs()?);
			let (scale, source_identity) =
				step.exchange(|lane| tree::input_summary(lane, &shard))?;
			if scale == 0. {
				return step.commit((), |(), _| Ok(PreparationOutcome::Zero { source_identity }));
			}
			let (buffers, norm, phase) = step.exchange(|lane| {
				tree::compile(
					lane,
					&shard,
					scale,
					tree::CompileBuffers {
						levels,
						mass,
						phases,
						send,
						receive,
					},
					limits.chunk_elements,
				)
			})?;
			let tree::CompileBuffers {
				levels,
				mass,
				phases,
				send,
				receive,
			} = buffers;
			if !(norm.is_finite()
				&& norm > 0.
				&& phase.is_finite()
				&& levels
					.iter()
					.flat_map(|l| l.y.iter().chain(&l.z))
					.all(|v| v.is_finite()))
			{
				return Err(Error::Value("nonfinite preparation tree"));
			}
			let table_identity =
				step.exchange(|lane| tree::table_identity(lane, &levels, shard.rank, shard.parts))?;
			drop(mass);
			drop(phases);
			let AmplitudeShard {
				logical,
				dimension,
				rank,
				parts,
				values,
				..
			} = shard;
			drop(values);
			step.commit((), |(), effect| {
				drop(temporary);
				Ok(PreparationOutcome::Prepared(PreparedAmplitudes::new(
					self,
					effect.sequence(),
					logical,
					dimension,
					rank,
					parts,
					levels,
					norm,
					phase,
					[source_identity, table_identity],
					resources,
					limits,
					stamp,
					send,
					receive,
					reservation,
				)))
			})
		})
	}
}
