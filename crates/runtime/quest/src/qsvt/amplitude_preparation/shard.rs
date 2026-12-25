//! Local amplitude shards, resource limits and preparation cost planning.
use super::owner::PreparedAmplitudes;
use super::tree;
use crate::{
	Complex64, Error, Result,
	collective::{CollectiveEnvironment, NodePlacement, Step},
	environment::RuntimeResources,
	values::reserve_vec,
};

pub(super) type AmplitudeStep<'s, 'comm, 'runtime> =
	Step<'s, CollectiveEnvironment<'comm, 'runtime>>;

/// One disjoint contiguous partition of the declared padded input.
/// Values contain only logical amplitudes in this partition; padding is implicit.
pub struct AmplitudeShard {
	pub(super) logical: usize,
	pub(super) dimension: usize,
	pub(super) rank: usize,
	pub(super) parts: usize,
	pub(super) start: usize,
	pub(super) values: Vec<Complex64>,
}
impl AmplitudeShard {
	/// Create input directly from global indices owned by this rank.
	/// # Errors
	/// Rejects unsupported partitioning, local storage overflow, allocation or generator failure.
	pub fn from_fn(
		logical: usize,
		rank: usize,
		parts: usize,
		max_local_bytes: usize,
		mut value: impl FnMut(usize) -> Result<Complex64>,
	) -> Result<Self> {
		let dimension = logical.checked_next_power_of_two().ok_or(Error::Overflow)?;
		let (start, count) = partition(logical, dimension, rank, parts)?;
		if count
			.checked_mul(size_of::<Complex64>())
			.is_none_or(|n| n > max_local_bytes)
		{
			return Err(Error::Value("amplitude shard creation budget"));
		}
		let mut values = reserve_vec(count)?;
		for index in start..start.checked_add(count).ok_or(Error::Overflow)? {
			values.push(value(index)?);
		}
		Self::from_parts(logical, dimension, rank, parts, start, values)
	}
	/// Import already local values with explicit ownership. No complete vector is partitioned.
	/// # Errors
	/// Rejects malformed logical/padded dimensions, ownership or nonfinite input.
	pub fn from_parts(
		logical: usize,
		dimension: usize,
		rank: usize,
		parts: usize,
		start: usize,
		values: Vec<Complex64>,
	) -> Result<Self> {
		let expected = partition(logical, dimension, rank, parts)?;
		if expected != (start, values.len())
			|| values
				.iter()
				.any(|v| !v.re.is_finite() || !v.im.is_finite())
		{
			return Err(Error::Value("malformed amplitude shard"));
		}
		Ok(Self {
			logical,
			dimension,
			rank,
			parts,
			start,
			values,
		})
	}
	#[must_use]
	pub fn local_values(&self) -> &[Complex64] {
		&self.values
	}
	#[must_use]
	pub const fn start(&self) -> usize {
		self.start
	}
}
pub(super) fn partition(
	logical: usize,
	dimension: usize,
	rank: usize,
	parts: usize,
) -> Result<(usize, usize)> {
	if logical == 0
		|| !parts.is_power_of_two()
		|| parts > dimension
		|| rank >= parts
		|| logical.checked_next_power_of_two() != Some(dimension)
	{
		return Err(Error::Value("unsupported amplitude partition"));
	}
	let extent = dimension.checked_div(parts).ok_or(Error::Overflow)?;
	let start = rank.checked_mul(extent).ok_or(Error::Overflow)?;
	Ok((start, logical.saturating_sub(start).min(extent)))
}
/// All limits bind construction and every later replay, including caller state memory.
#[derive(Clone, Copy, Debug)]
pub struct DistributedPreparationLimits {
	pub max_dimension: usize,
	pub max_compile_work: usize,
	pub max_gates: usize,
	pub max_query_work: usize,
	pub max_native_dispatches: usize,
	pub max_transport_bytes: usize,
	pub max_local_bytes: usize,
	pub chunk_elements: usize,
}
impl Default for DistributedPreparationLimits {
	fn default() -> Self {
		Self {
			max_dimension: 1_048_576,
			max_compile_work: 67_108_864,
			max_gates: 8_388_608,
			max_query_work: 67_108_864,
			max_native_dispatches: 67_108_864,
			max_transport_bytes: usize::MAX,
			max_local_bytes: 268_435_456,
			chunk_elements: 64,
		}
	}
}
/// Application-byte and logical transport accounting, excluding MPI implementation internals.
#[derive(Clone, Copy, Debug)]
pub struct DistributedPreparationResources {
	pub padded_dimension: usize,
	pub local_coefficients: usize,
	pub elementary_gates: usize,
	pub compile_work: usize,
	pub coefficient_queries: usize,
	/// Logical index lookup and mapping work. Native apply also charges full-register control scans.
	pub query_work: usize,
	pub retained_bytes: usize,
	pub construction_peak_bytes: usize,
	/// Global directed-payload ceiling with a conservative coordination allowance.
	pub construction_transport_bytes: usize,
	/// Global directed-payload ceiling for one complete replay, including coordination.
	pub replay_transport_bytes: usize,
	pub max_packet_bytes: usize,
	/// Exact payload and frame counts for this rank's Walsh pair exchanges.
	pub butterfly_sent_bytes: usize,
	pub butterfly_received_bytes: usize,
	pub butterfly_messages: usize,
}
pub(super) struct Level {
	pub(super) y: Vec<f64>,
	pub(super) z: Vec<f64>,
}
impl Level {
	pub(super) fn owner_index(count: usize, parts: usize, index: usize) -> Result<(usize, usize)> {
		if index >= count {
			return Err(Error::Value("amplitude coefficient index"));
		}
		if count >= parts {
			let local = count.checked_div(parts).ok_or(Error::Overflow)?;
			Ok((
				index.checked_div(local).ok_or(Error::Overflow)?,
				index.checked_rem(local).ok_or(Error::Overflow)?,
			))
		} else {
			Ok((
				index
					.checked_mul(parts.checked_div(count).ok_or(Error::Overflow)?)
					.ok_or(Error::Overflow)?,
				0,
			))
		}
	}
	pub(super) fn count(count: usize, rank: usize, parts: usize) -> Result<usize> {
		Ok(if count >= parts {
			count.checked_div(parts).ok_or(Error::Overflow)?
		} else {
			usize::from(
				rank.checked_rem(parts.checked_div(count).ok_or(Error::Overflow)?) == Some(0),
			)
		})
	}
}
#[allow(
	clippy::too_many_lines,
	reason = "One checked formula admits simultaneous input, tree, tables, buffers and replay costs before allocation"
)]
pub(super) fn resource_plan(
	shard: &AmplitudeShard,
	limits: DistributedPreparationLimits,
) -> Result<DistributedPreparationResources> {
	let dimension = shard.dimension;
	let qubits = usize::try_from(dimension.ilog2()).map_err(|_| Error::Overflow)?;
	if dimension > limits.max_dimension || limits.chunk_elements == 0 {
		return Err(Error::Value("amplitude capacity declaration"));
	}
	let packet = limits
		.chunk_elements
		.checked_mul(16)
		.filter(|n| i32::try_from(*n).is_ok())
		.ok_or(Error::Overflow)?;
	let mut coefficients = 0usize;
	for depth in 0..qubits {
		coefficients = coefficients
			.checked_add(
				Level::count(1usize << depth, shard.rank, shard.parts)?
					.checked_mul(2)
					.ok_or(Error::Overflow)?,
			)
			.ok_or(Error::Overflow)?;
	}
	let retained = coefficients
		.checked_mul(8)
		.and_then(|n| n.checked_add(qubits.checked_mul(size_of::<Level>())?))
		.and_then(|n| n.checked_add(packet.checked_mul(2)?))
		.and_then(|n| n.checked_add(const { size_of::<PreparedAmplitudes<'_, '_, '_>>() + 256 }))
		.ok_or(Error::Overflow)?;
	let extent = dimension.checked_div(shard.parts).ok_or(Error::Overflow)?;
	let peak = extent
		.checked_mul(32)
		.and_then(|n| n.checked_add(shard.values.capacity().checked_mul(16)?))
		.and_then(|n| n.checked_add(retained))
		.and_then(|n| n.checked_add(8192))
		.ok_or(Error::Overflow)?;
	let work = qubits
		.checked_mul(2)
		.and_then(|n| n.checked_add(16))
		.and_then(|n| n.checked_mul(extent))
		.and_then(|n| n.checked_add(shard.parts.checked_mul(64)?))
		.and_then(|n| n.checked_add(qubits.checked_mul(8)?))
		.ok_or(Error::Overflow)?;
	let queries = dimension
		.checked_sub(1)
		.and_then(|n| n.checked_mul(2))
		.ok_or(Error::Overflow)?;

	let gates = if dimension == 1 {
		1
	} else {
		dimension
			.checked_mul(5)
			.and_then(|n| n.checked_sub(6))
			.ok_or(Error::Overflow)?
	};
	let query_work = queries
		.checked_mul(qubits.checked_add(1).ok_or(Error::Overflow)?)
		.and_then(|n| {
			gates
				.checked_mul(qubits.checked_mul(2)?.checked_add(1)?)
				.and_then(|g| n.checked_add(g))
		})
		.ok_or(Error::Overflow)?;
	let (butterfly_sent_bytes, butterfly_messages) =
		tree::butterfly_cost(dimension, shard.rank, shard.parts, limits.chunk_elements)?;
	let replay_transport = queries
		.checked_mul(8)
		.and_then(|n| n.checked_mul(shard.parts.saturating_sub(1)))
		.and_then(|n| n.checked_add(shard.parts.checked_mul(shard.parts)?.checked_mul(4096)?))
		.ok_or(Error::Overflow)?;
	let construction_transport = dimension
		.checked_mul(qubits)
		.and_then(|n| n.checked_mul(32))
		.and_then(|n| n.checked_add(shard.parts.checked_mul(shard.parts)?.checked_mul(4096)?))
		.ok_or(Error::Overflow)?;
	if peak > limits.max_local_bytes
		|| work > limits.max_compile_work
		|| gates > limits.max_gates
		|| query_work > limits.max_query_work
		|| construction_transport
			.checked_add(replay_transport)
			.is_none_or(|n| n > limits.max_transport_bytes)
	{
		return Err(Error::Value(
			"amplitude preparation work/storage/transport budget",
		));
	}
	Ok(DistributedPreparationResources {
		padded_dimension: dimension,
		local_coefficients: coefficients,
		elementary_gates: gates,
		compile_work: work,
		coefficient_queries: queries,
		query_work,
		retained_bytes: retained,
		construction_peak_bytes: peak,
		construction_transport_bytes: construction_transport,
		replay_transport_bytes: replay_transport,
		max_packet_bytes: packet,
		butterfly_sent_bytes,
		butterfly_received_bytes: butterfly_sent_bytes,
		butterfly_messages,
	})
}
/// The live peak on the most loaded rank must fit one rank's and one node's budget.
pub(super) fn capacity(
	step: &mut AmplitudeStep<'_, '_, '_>,
	resources: &RuntimeResources,
	extra: usize,
	limits: DistributedPreparationLimits,
	placement: NodePlacement,
) -> Result<()> {
	let peak = resources
		.allocated_bytes()
		.checked_add(extra)
		.ok_or(Error::Overflow)?;
	let maximum = step.agree_max(peak)?;
	if maximum > limits.max_local_bytes
		|| maximum
			.checked_mul(placement.ranks_per_node(step.ranks()))
			.is_none_or(|n| n > placement.node_budget.bytes())
	{
		return Err(Error::Value("amplitude live rank/node capacity"));
	}
	Ok(())
}
