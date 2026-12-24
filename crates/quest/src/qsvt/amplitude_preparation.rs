//! Coherent preparation from contiguous, genuinely local amplitude partitions.
//!
//! Only owned coefficient tables and bounded transport buffers persist. Scalar
//! coefficient delivery is a charged baseline, not a logarithmic gate-count claim.
use crate::{
	Complex64, Error, Result,
	collective::NativeRegister,
	collective::{
		CollectiveEnvironment, CollectiveRegister, ExecutionContext, NodePlacement, Operation,
		Sequence, Step,
	},
	environment::{Reservation, RuntimeResources},
	preparation::NumericalStamp,
	qsvt::replay_native::{ReplayAdmission, ReplayGateExecutor},
	values::reserve_vec,
};
use quest_qsvt::replay::ReplayGate;
use quest_qsvt::state_preparation::{map_preparation_gate, visit_preparation_gates};
mod tree;
mod wire;
use wire::broadcast;
type AmplitudeStep<'s, 'comm, 'runtime> = Step<'s, CollectiveEnvironment<'comm, 'runtime>>;
type AmplitudeExecutor<'env, 'comm, 'runtime> =
	ReplayGateExecutor<'env, CollectiveEnvironment<'comm, 'runtime>>;

/// One disjoint contiguous partition of the declared padded input.
/// Values contain only logical amplitudes in this partition; padding is implicit.
pub struct AmplitudeShard {
	logical: usize,
	dimension: usize,
	rank: usize,
	parts: usize,
	start: usize,
	values: Vec<Complex64>,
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
fn partition(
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
struct Level {
	y: Vec<f64>,
	z: Vec<f64>,
}
impl Level {
	fn owner_index(count: usize, parts: usize, index: usize) -> Result<(usize, usize)> {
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
	fn count(count: usize, rank: usize, parts: usize) -> Result<usize> {
		Ok(if count >= parts {
			count.checked_div(parts).ok_or(Error::Overflow)?
		} else {
			usize::from(
				rank.checked_rem(parts.checked_div(count).ok_or(Error::Overflow)?) == Some(0),
			)
		})
	}
}
/// Zero RHS has no normalized state; this outcome owns no compiled preparation.
#[allow(
	clippy::large_enum_variant,
	reason = "The fallibly admitted owner returns by value without an additional infallible heap allocation"
)]
pub enum PreparationOutcome<'env, 'comm, 'runtime> {
	Zero { source_identity: u64 },
	Prepared(PreparedAmplitudes<'env, 'comm, 'runtime>),
}
/// Environment-bound immutable coefficient owner, norm, identity and reusable bounded buffers.
pub struct PreparedAmplitudes<'env, 'comm, 'runtime> {
	environment: &'env CollectiveEnvironment<'comm, 'runtime>,
	id: Sequence,
	logical: usize,
	dimension: usize,
	rank: usize,
	parts: usize,
	levels: Vec<Level>,
	norm: f64,
	phase: f64,
	identity: [u64; 2],
	resources: DistributedPreparationResources,
	limits: DistributedPreparationLimits,
	/// Environment, state vectors of any width, and the frozen fingerprint.
	stamp: NumericalStamp<'env>,
	send: Vec<u8>,
	receive: Vec<u8>,
	_reservation: Reservation<'env>,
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
			let mut mass = tree::zeroes(extent.checked_mul(2).ok_or(Error::Overflow)?)?;
			let mut phases = tree::zeroes(extent.checked_mul(2).ok_or(Error::Overflow)?)?;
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
			let (norm, phase) = step.exchange(|lane| {
				tree::compile(
					lane,
					&shard,
					scale,
					&mut levels,
					&mut mass,
					&mut phases,
					&mut send,
					&mut receive,
					limits.chunk_elements,
				)
			})?;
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
				Ok(PreparationOutcome::Prepared(PreparedAmplitudes {
					environment: self,
					id: effect.sequence(),
					logical,
					dimension,
					rank,
					parts,
					levels,
					norm,
					phase,
					identity: [source_identity, table_identity],
					resources,
					limits,
					stamp,
					send,
					receive,
					_reservation: reservation,
				}))
			})
		})
	}
}
#[allow(
	clippy::too_many_lines,
	reason = "One checked formula admits simultaneous input, tree, tables, buffers and replay costs before allocation"
)]
fn resource_plan(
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
fn capacity(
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
impl<'env, 'comm, 'runtime> PreparedAmplitudes<'env, 'comm, 'runtime> {
	#[must_use]
	pub const fn norm(&self) -> f64 {
		self.norm
	}
	#[must_use]
	/// Deterministic input/table fingerprints, not a cryptographic or numerical certificate.
	pub const fn source_identity(&self) -> [u64; 2] {
		self.identity
	}
	#[must_use]
	pub const fn resources(&self) -> DistributedPreparationResources {
		self.resources
	}
	fn admit(
		&self,
		step: &mut AmplitudeStep<'_, '_, '_>,
		targets: &[usize],
		mask: usize,
		value: usize,
		adjoint: bool,
		width: Option<usize>,
	) -> Result<()> {
		if targets.len() != self.levels.len() || value & !mask != 0 {
			return Err(Error::Value("amplitude replay operands"));
		}
		let mut occupied = mask;
		for &target in targets {
			let bit = 1usize
				.checked_shl(u32::try_from(target).map_err(|_| Error::Overflow)?)
				.ok_or(Error::Overflow)?;
			if occupied & bit != 0 || width.is_some_and(|w| target >= w) {
				return Err(Error::Value("amplitude replay overlap/width"));
			}
			occupied |= bit;
		}
		if width.is_some_and(|w| {
			mask >= 1usize
				.checked_shl(u32::try_from(w).unwrap_or(u32::MAX))
				.unwrap_or(0)
		}) {
			return Err(Error::Value("amplitude replay control width"));
		}
		for word in [
			self.identity[0],
			self.identity[1],
			self.norm.to_bits(),
			self.phase.to_bits(),
		] {
			step.require_equal(&word.to_le_bytes());
		}
		for word in [
			self.logical,
			self.dimension,
			mask,
			value,
			usize::from(adjoint),
			width.unwrap_or(usize::MAX),
		]
		.into_iter()
		.chain(targets.iter().copied())
		{
			step.require_equal(
				&u64::try_from(word)
					.map_err(|_| Error::Overflow)?
					.to_le_bytes(),
			);
		}
		capacity(
			step,
			&self.environment.resources,
			8192,
			self.limits,
			self.environment.node_placement(),
		)
	}
	fn replay(
		&mut self,
		lane: &mut crate::collective::MpiCollectiveLane<'_>,
		targets: &[usize],
		mask: usize,
		value: usize,
		adjoint: bool,
		visitor: &mut dyn FnMut(ReplayGate) -> quest_qsvt::Result<()>,
	) -> quest_qsvt::Result<()> {
		visit_preparation_gates(
			self.levels.len(),
			self.phase,
			adjoint,
			&mut |depth, is_z, index| {
				let (owner, offset) = Level::owner_index(1usize << depth, self.parts, index)
					.map_err(|_| quest_qsvt::Error::Encoding("amplitude coefficient ownership"))?;
				let packet = self
					.receive
					.get_mut(..8)
					.ok_or(quest_qsvt::Error::Encoding("amplitude receive buffer"))?;
				if self.rank == owner {
					let level = self
						.levels
						.get(depth)
						.ok_or(quest_qsvt::Error::Encoding("amplitude table level"))?;
					let word = (if is_z { &level.z } else { &level.y })
						.get(offset)
						.ok_or(quest_qsvt::Error::Encoding("amplitude table coefficient"))?
						.to_le_bytes();
					let send = self
						.send
						.get_mut(..8)
						.ok_or(quest_qsvt::Error::Encoding("amplitude send buffer"))?;
					send.copy_from_slice(&word);
					packet.copy_from_slice(send);
				} else {
					packet.fill(0);
				}
				broadcast(lane, owner, packet)
					.map_err(|_| quest_qsvt::Error::Encoding("amplitude coefficient transport"))?;
				Ok(f64::from_le_bytes(packet.try_into().map_err(|_| {
					quest_qsvt::Error::Encoding("amplitude scalar packet")
				})?))
			},
			&mut |gate| visitor(map_preparation_gate(gate, targets, mask, value)?),
		)
	}
	/// Collectively stream a bounded primitive replay from frozen distributed coefficients.
	/// # Errors
	/// Rejects a changed numerical configuration (`ConfigurationChanged`) and
	/// metadata/layout/capacity before emission. Any subsequent visitor or transport failure aborts MPI.
	pub fn visit_mapped_gates(
		&mut self,
		targets: &[usize],
		mask: usize,
		value: usize,
		adjoint: bool,
		visitor: &mut dyn FnMut(ReplayGate) -> quest_qsvt::Result<()>,
	) -> Result<()> {
		let environment = self.environment;
		environment.step(Operation::AmplitudeVisit, &[self.id], |step| {
			// No register: the frozen fingerprint is the whole run admission.
			self.stamp
				.admit_environment(&self.stamp.environment().fingerprint()?)?;
			self.admit(step, targets, mask, value, adjoint, None)?;
			step.commit((), |(), effect| {
				self.replay(&mut effect.lane(), targets, mask, value, adjoint, visitor)
					.map_err(|_| Error::Value("amplitude visitor failed after replay entry"))
			})
		})
	}
	/// Run admission against the register, then layout, capacity, replay work and every
	/// gate of the stream.
	fn admit_replay(
		&self,
		step: &mut AmplitudeStep<'_, '_, '_>,
		register: &CollectiveRegister<'_, 'comm, 'runtime>,
		targets: &[usize],
		mask: usize,
		value: usize,
		adjoint: bool,
	) -> Result<(
		AmplitudeExecutor<'env, 'comm, 'runtime>,
		ReplayAdmission<'env>,
	)> {
		self.stamp
			.admit_run(register.shape(), &self.stamp.environment().fingerprint()?)?;
		step.require_equal(&self.id.get().to_le_bytes());
		step.require_equal(&register.id.get().to_le_bytes());
		let width = register.num_qubits().get();
		let executor =
			ReplayGateExecutor::prepare_locally(self.environment, register.num_qubits())?;
		self.admit(step, targets, mask, value, adjoint, Some(width))?;
		let dispatches = self
			.resources
			.elementary_gates
			.checked_mul(
				width
					.checked_mul(2)
					.and_then(|n| n.checked_add(1))
					.ok_or(Error::Overflow)?,
			)
			.ok_or(Error::Overflow)?;
		let work = self
			.resources
			.elementary_gates
			.checked_mul(width.checked_add(1).ok_or(Error::Overflow)?)
			.and_then(|n| n.checked_add(self.resources.query_work))
			.ok_or(Error::Overflow)?;
		if dispatches > self.limits.max_native_dispatches || work > self.limits.max_query_work {
			return Err(Error::Value("amplitude native replay work budget"));
		}
		// Only the effect may move coefficients between ranks. Preparation proved them
		// finite, and no gate's validity or cost depends on another property of its angle,
		// so a zero stands in for each.
		let admission = executor
			.admit(register, |visit| {
				visit_preparation_gates(
					self.levels.len(),
					self.phase,
					adjoint,
					&mut |_, _, _| Ok(0.),
					&mut |gate| visit(map_preparation_gate(gate, targets, mask, value)?),
				)
			})
			.map_err(replay_error)?;
		Ok((executor, admission))
	}
	/// Collectively check complete native replay admission without changing state or coefficients.
	///
	/// Checks the same owner, layout, limits, live capacity, native partition and
	/// ephemeral executor reservation as `apply`; releases scratch before returning.
	/// Actual `apply` repeats admission, so callers must not introduce new resource
	/// owners or change numerical settings between preflight and replay.
	/// # Errors
	/// Collectively rejects any native replay admission failure before mutation: a
	/// register of another environment (`RegisterMismatch`), a changed numerical
	/// configuration (`ConfigurationChanged`), layout, capacity or replay work.
	pub fn admit_apply(
		&self,
		register: &CollectiveRegister<'_, 'comm, 'runtime>,
		targets: &[usize],
		mask: usize,
		value: usize,
		adjoint: bool,
	) -> Result<()> {
		self.environment
			.step(Operation::AmplitudeAdmitApply, &[], |step| {
				let admitted = self.admit_replay(step, register, targets, mask, value, adjoint)?;
				drop(admitted);
				step.commit((), |(), _| Ok(()))
			})
	}

	/// Replay a full coherent preparation or its adjoint using checked native primitives.
	/// # Errors
	/// Collectively rejects, before mutation, a register of another environment
	/// (`RegisterMismatch`), a changed numerical configuration (`ConfigurationChanged`)
	/// and layout/budget mismatch; subsequent failure is fatal.
	pub fn apply(
		&mut self,
		register: &mut CollectiveRegister<'_, 'comm, 'runtime>,
		targets: &[usize],
		mask: usize,
		value: usize,
		adjoint: bool,
	) -> Result<()> {
		let environment = self.environment;
		environment.step(Operation::AmplitudeApply, &[], |step| {
			let admitted = self.admit_replay(step, register, targets, mask, value, adjoint)?;
			step.commit(admitted, |(mut executor, admission), effect| {
				let native = effect.register(register);
				executor
					.apply_native(native, &admission, |visit| {
						self.replay(&mut effect.lane(), targets, mask, value, adjoint, visit)
					})
					.map_err(replay_error)
			})
		})
	}
}
/// The runtime error behind a failed replay.
fn replay_error(error: super::Error) -> Error {
	match error {
		super::Error::Runtime(error) => error,
		_ => Error::Value("amplitude native replay failed"),
	}
}
