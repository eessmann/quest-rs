//! Whole matching unitaries using owned coefficient shards and local native states.
pub use super::batched::RoutingStatistics;
use super::batched::{BatchExecution, RoutingWorkspace};
use super::{MatchingLayout, reserve_descriptor, staging::RoutingState};
use crate::qsvt::Result;
use crate::{
	Complex64, QubitCount,
	collective::{
		CollectiveEnvironment, CollectiveRegister, ExecutionContext, MpiCollectiveLane,
		NodePlacement, Operation, Sequence, Step,
	},
	environment::Reservation,
};
use quest_qsvt::{
	CyclicPartition, FrozenMatchingRecord, MatchingHeader, MatchingShard, RecordCoverage,
};
type MatchingStep<'s, 'comm, 'runtime> = Step<'s, CollectiveEnvironment<'comm, 'runtime>>;
fn transfer(
	lane: &mut MpiCollectiveLane<'_>,
	rank: usize,
	sender: usize,
	receiver: usize,
	packet: &mut [u8],
) -> crate::Result<()> {
	if sender == receiver {
		return Ok(());
	}
	if rank == sender {
		lane.send_bytes(
			packet,
			i32::try_from(receiver).map_err(|_| crate::Error::Overflow)?,
			3010,
		)?;
	} else if rank == receiver {
		let payload_length = lane.receive_bytes(
			packet,
			i32::try_from(sender).map_err(|_| crate::Error::Overflow)?,
			3010,
		)?;
		if payload_length != packet.len() {
			return Err(crate::Error::Value("matching packet length"));
		}
	}
	Ok(())
}
pub(super) fn put(packet: &mut [u8], index: usize, value: u64) -> crate::Result<()> {
	let start = index.checked_mul(8).ok_or(crate::Error::Overflow)?;
	packet
		.get_mut(start..start.checked_add(8).ok_or(crate::Error::Overflow)?)
		.ok_or(crate::Error::Value("matching packet field"))?
		.copy_from_slice(&value.to_le_bytes());
	Ok(())
}
pub(super) fn get(packet: &[u8], index: usize) -> crate::Result<u64> {
	let start = index.checked_mul(8).ok_or(crate::Error::Overflow)?;
	let field = packet
		.get(start..start.checked_add(8).ok_or(crate::Error::Overflow)?)
		.ok_or(crate::Error::Value("matching packet field"))?;
	Ok(u64::from_le_bytes(field.try_into().map_err(|_| {
		crate::Error::Value("matching packet field")
	})?))
}
fn manifest(
	header: MatchingHeader,
	layout: &MatchingLayout,
	parts: usize,
) -> crate::Result<Vec<u8>> {
	let mut payload = Vec::new();
	let header = header.to_words().map_err(|_| crate::Error::Overflow)?;
	let shape = [layout.count.get(), parts].map(u64::try_from);
	for value in header {
		payload.extend_from_slice(&value.to_le_bytes());
	}
	for value in shape {
		payload.extend_from_slice(&value.map_err(|_| crate::Error::Overflow)?.to_le_bytes());
	}
	for &target in &layout.targets {
		payload.extend_from_slice(
			&u64::try_from(target)
				.map_err(|_| crate::Error::Overflow)?
				.to_le_bytes(),
		);
	}
	Ok(payload)
}
/// The sum of every rank's record coverage: one broadcast per rank, inside an
/// exchange. Native preparation and persisted loading share this reduction.
pub(crate) fn reduce_coverage(
	lane: &mut MpiCollectiveLane<'_>,
	partition: CyclicPartition,
	own: RecordCoverage,
) -> crate::Result<RecordCoverage> {
	let mut total = RecordCoverage::default();
	for peer in 0..partition.count() {
		let mut packet = [0u8; 16];
		put(
			&mut packet,
			0,
			u64::try_from(own.count).map_err(|_| crate::Error::Overflow)?,
		)?;
		put(&mut packet, 1, own.digest)?;
		lane.broadcast_bytes(
			i32::try_from(peer).map_err(|_| crate::Error::Overflow)?,
			&mut packet,
		);
		total = total
			.combine(RecordCoverage {
				count: usize::try_from(get(&packet, 0)?).map_err(|_| crate::Error::Overflow)?,
				digest: get(&packet, 1)?,
			})
			.map_err(|_| crate::Error::Overflow)?;
	}
	Ok(total)
}
/// Every rank's records together must be exactly the ones the header describes.
fn admit_coverage(step: &mut MatchingStep<'_, '_, '_>, shard: &MatchingShard) -> crate::Result<()> {
	let own = shard.coverage().map_err(|_| crate::Error::Overflow)?;
	let total = step.exchange(|lane| reduce_coverage(lane, shard.partition(), own))?;
	total
		.check(shard.header())
		.map_err(|_| crate::Error::Value("matching payload differs from manifest"))
}
fn admit_validation_capacity(
	step: &mut MatchingStep<'_, '_, '_>,
	incoming_capacity: usize,
	resources: &crate::environment::RuntimeResources,
	validation: &mut Reservation<'_>,
	count: QubitCount,
	parts: usize,
	placement: NodePlacement,
) -> crate::Result<()> {
	let bytes = incoming_capacity
		.checked_mul(size_of::<(usize, usize)>())
		.ok_or(crate::Error::Overflow)?;
	// The validation charge was taken before `incoming` was allocated, and covers it.
	validation.shrink_to(bytes)?;
	let baseline = resources
		.allocated_bytes()
		.checked_sub(validation.bytes())
		.ok_or(crate::Error::Overflow)?;
	let runtime = preparation_scratch_bytes(count, parts, 0)?;
	let peak = baseline
		.checked_add(validation.bytes().max(runtime))
		.ok_or(crate::Error::Overflow)?;
	if peak > resources.memory_budget().bytes() {
		return Err(crate::Error::Budget {
			requested: peak,
			available: resources.memory_budget().bytes(),
		});
	}
	admit_node_peak(step, peak, placement)
}
const fn record_key(record: &FrozenMatchingRecord) -> (usize, usize) {
	let column = record.column();
	(column.color, column.source)
}
// Only counts are broadcast. Completion columns travel directly to their
// destination owner, which checks uniqueness and exact closure against its keys.
fn admit_permutation(
	step: &mut MatchingStep<'_, '_, '_>,
	shard: &MatchingShard,
	resources: &crate::environment::RuntimeResources,
	validation: &mut Reservation<'_>,
	count: QubitCount,
	placement: NodePlacement,
) -> crate::Result<()> {
	let parts = shard.partition().count();
	let mut incoming = crate::values::reserve_vec::<(usize, usize)>(shard.records().len())?;
	admit_validation_capacity(
		step,
		incoming.capacity(),
		resources,
		validation,
		count,
		parts,
		placement,
	)?;
	let mut valid = step.exchange(|lane| route_completion(lane, shard, &mut incoming))?;
	incoming.sort_unstable();
	if incoming.windows(2).any(|pair| matches!(pair,[a,b] if a==b)) {
		valid = false;
	}
	if incoming.len() != shard.records().len() {
		valid = false;
	}
	if !valid {
		return Err(crate::Error::Value(
			"matching completion is not a closed bijection",
		));
	}
	Ok(())
}
/// Route every record's completion key to its destination owner.
fn route_completion(
	lane: &mut MpiCollectiveLane<'_>,
	shard: &MatchingShard,
	incoming: &mut Vec<(usize, usize)>,
) -> crate::Result<bool> {
	let rank = shard.partition().index();
	let parts = shard.partition().count();
	let mut valid = true;
	for sender in 0..parts {
		let mut count = u64::try_from(if sender == rank {
			shard.records().len()
		} else {
			0
		})
		.map_err(|_| crate::Error::Overflow)?
		.to_le_bytes();
		lane.broadcast_bytes(
			i32::try_from(sender).map_err(|_| crate::Error::Overflow)?,
			&mut count,
		);
		let count =
			usize::try_from(u64::from_le_bytes(count)).map_err(|_| crate::Error::Overflow)?;
		for index in 0..count {
			for receiver in 0..parts {
				let mut packet = [0u8; 24];
				if rank == sender {
					let record = shard
						.records()
						.get(index)
						.ok_or(crate::Error::Value("matching shard record index"))?
						.column();
					if shard.partition().owner(record.destination) == receiver {
						put(&mut packet, 0, 1)?;
						put(
							&mut packet,
							1,
							u64::try_from(record.color).map_err(|_| crate::Error::Overflow)?,
						)?;
						put(
							&mut packet,
							2,
							u64::try_from(record.destination)
								.map_err(|_| crate::Error::Overflow)?,
						)?;
					}
				}
				transfer(lane, rank, sender, receiver, &mut packet)?;
				if rank == receiver && get(&packet, 0)? == 1 {
					let key = (
						usize::try_from(get(&packet, 1)?).map_err(|_| crate::Error::Overflow)?,
						usize::try_from(get(&packet, 2)?).map_err(|_| crate::Error::Overflow)?,
					);
					if incoming.len() >= shard.records().len() {
						valid = false;
					} else {
						incoming.push(key);
					}
					if shard
						.records()
						.binary_search_by_key(&key, record_key)
						.is_err()
					{
						valid = false;
					}
				}
			}
		}
	}
	Ok(valid)
}

/// Shared requested-capacity preparation formula; actual vectors are reconciled separately.
pub(crate) fn preparation_scratch_bytes(
	count: QubitCount,
	parts: usize,
	records: usize,
) -> crate::Result<usize> {
	let validation = records
		.checked_mul(size_of::<(usize, usize)>())
		.and_then(|n| n.checked_add(quest_qsvt::RECORD_FINGERPRINT_SCRATCH_BYTES))
		.ok_or(crate::Error::Overflow)?;
	let state = owned_scratch_bytes(count, parts)?;
	let runtime = RoutingWorkspace::bytes()?
		.checked_add(state)
		.ok_or(crate::Error::Overflow)?;
	Ok(validation.max(runtime))
}

fn owned_scratch_bytes(count: QubitCount, parts: usize) -> crate::Result<usize> {
	if !parts.is_power_of_two() || count.dimension() < parts {
		return Err(crate::Error::Value(
			"matching communicator or state dimension",
		));
	}
	crate::values::bytes_for(
		count
			.dimension()
			.checked_div(parts)
			.ok_or(crate::Error::Overflow)?,
		4,
	)
}

fn admit_peak(
	step: &mut MatchingStep<'_, '_, '_>,
	resources: &crate::environment::RuntimeResources,
	shard: &MatchingShard,
	count: QubitCount,
	placement: NodePlacement,
) -> crate::Result<()> {
	let scratch =
		preparation_scratch_bytes(count, shard.partition().count(), shard.records().len())?;
	let peak = resources
		.allocated_bytes()
		.checked_add(scratch)
		.ok_or(crate::Error::Overflow)?;
	if peak > resources.memory_budget().bytes() {
		return Err(crate::Error::Budget {
			requested: peak,
			available: resources.memory_budget().bytes(),
		});
	}
	admit_node_peak(step, peak, placement)
}

/// The most loaded rank's peak, times the ranks on one node, must fit the node.
/// Node placement is common to every rank (the environment's build step compared
/// it), so an unbounded node budget skips the agreement on every rank alike.
fn admit_node_peak(
	step: &mut MatchingStep<'_, '_, '_>,
	peak: usize,
	placement: NodePlacement,
) -> crate::Result<()> {
	if placement.node_budget.bytes() == usize::MAX {
		return Ok(());
	}
	let maximum_peak = step.agree_max(peak)?;
	let requested = maximum_peak
		.checked_mul(placement.ranks_per_node(step.ranks()))
		.ok_or(crate::Error::Overflow)?;
	if requested > placement.node_budget.bytes() {
		return Err(crate::Error::Budget {
			requested,
			available: placement.node_budget.bytes(),
		});
	}
	Ok(())
}

/// Prepared CPU/MPI unitary with bounded routing workspace.
///
/// Only this rank's immutable coefficient partition,
/// scalar manifest, mapped targets and bounded routing buffers are owned.
/// Every deployment owns an admitted scratch register for permutation output.
pub struct PreparedMatching<'env, 'comm, 'runtime> {
	environment: &'env CollectiveEnvironment<'comm, 'runtime>,
	scratch: CollectiveRegister<'env, 'comm, 'runtime>,
	shard: MatchingShard,
	layout: MatchingLayout,
	reservation: Reservation<'env>,
	id: Sequence,
	routing: RoutingWorkspace,
	routing_reservation: Reservation<'env>,
	statistics: RoutingStatistics,
}
impl<'comm, 'runtime> CollectiveEnvironment<'comm, 'runtime> {
	/// Admit scalar identity, local shard ownership and global permutation closure
	/// before allocating bounded routing buffers and the independently owned scratch register.
	///
	/// No circuit is retained. Scratch owns one additional native state partition.
	/// Simultaneous node storage is bounded by the environment's node placement.
	/// # Errors
	/// Rejects inconsistent manifests/layouts, malformed shards, GPU execution or budgets collectively.
	pub fn prepare_matching(
		&self,
		shard: MatchingShard,
		count: QubitCount,
		targets: Vec<usize>,
	) -> Result<PreparedMatching<'_, 'comm, 'runtime>> {
		self.prepare_matching_placed(shard, count, targets, self.node_placement())
	}
	/// Prepare under a node placement narrower than the environment's, for callers
	/// that enforce a tighter rank cap at every native capacity boundary.
	pub(crate) fn prepare_matching_placed(
		&self,
		shard: MatchingShard,
		count: QubitCount,
		targets: Vec<usize>,
		placement: NodePlacement,
	) -> Result<PreparedMatching<'_, 'comm, 'runtime>> {
		let (shard, layout, reservation, routing, routing_reservation, id) =
			self.step(Operation::PrepareMatching, &[], |step| {
				if self.resources.capabilities().gpu
					|| shard.partition().index() != step.rank()
					|| shard.partition().count() != step.ranks()
				{
					return Err(crate::Error::Value(
						"matching shard ownership or CPU deployment",
					));
				}
				let layout = MatchingLayout::new(shard.header(), count, targets)?;
				step.require_equal(&manifest(
					shard.header(),
					&layout,
					shard.partition().count(),
				)?);
				let reservation = reserve_descriptor(&self.resources, &shard, &layout)?;
				admit_peak(step, &self.resources, &shard, count, placement)?;
				let mut validation = self.resources.reserve(
					shard
						.records()
						.len()
						.checked_mul(size_of::<(usize, usize)>())
						.and_then(|n| n.checked_add(quest_qsvt::RECORD_FINGERPRINT_SCRATCH_BYTES))
						.ok_or(crate::Error::Overflow)?,
				)?;
				admit_coverage(step, &shard)?;
				admit_permutation(
					step,
					&shard,
					&self.resources,
					&mut validation,
					count,
					placement,
				)?;
				drop(validation);
				let mut routing_reservation = self.resources.reserve(RoutingWorkspace::bytes()?)?;
				let routing = RoutingWorkspace::new()?;
				routing
					.retained_bytes()
					.and_then(|bytes| routing_reservation.shrink_to(bytes))?;
				let state = owned_scratch_bytes(count, shard.partition().count())?;
				let actual_peak = self
					.resources
					.allocated_bytes()
					.checked_add(state)
					.ok_or(crate::Error::Overflow)?;
				admit_node_peak(step, actual_peak, placement)?;
				step.commit(
					(shard, layout, reservation, routing, routing_reservation),
					|(shard, layout, reservation, routing, routing_reservation), effect| {
						Ok::<_, crate::Error>((
							shard,
							layout,
							reservation,
							routing,
							routing_reservation,
							effect.sequence(),
						))
					},
				)
			})?;
		// The scratch register is a step of its own: its rejection drops the admitted parts.
		let scratch = self.state_vector_local(count)?;
		Ok(PreparedMatching {
			environment: self,
			scratch,
			shard,
			layout,
			reservation,
			id,
			routing,
			routing_reservation,
			statistics: RoutingStatistics::default(),
		})
	}
}

// The processor sends an index only to its actual state owner. Other ranks
// receive an empty request. No rank learns the other owners' coefficient data.
fn remote_read(
	lane: &mut MpiCollectiveLane<'_>,
	rank: usize,
	parts: usize,
	processor: usize,
	local: usize,
	state: &RoutingState<'_, '_, '_>,
	index: Option<usize>,
) -> crate::Result<Complex64> {
	let mut result = Complex64::new(0.0, 0.0);
	for peer in 0..parts {
		let mut request = [0xffu8; 8];
		if rank == processor {
			let index = index.ok_or(crate::Error::Value("missing matching read index"))?;
			if index.checked_div(local) == Some(peer) {
				request = u64::try_from(index)
					.map_err(|_| crate::Error::Overflow)?
					.to_le_bytes();
			}
		}
		transfer(lane, rank, processor, peer, &mut request)?;
		let mut response = [0u8; 16];
		let active = (rank == processor || rank == peer) && u64::from_le_bytes(request) != u64::MAX;
		if rank == peer && active {
			let position =
				usize::try_from(u64::from_le_bytes(request)).map_err(|_| crate::Error::Overflow)?;
			if position.checked_div(local) != Some(peer) {
				return Err(crate::Error::Value("matching read outside owner"));
			}
			let value =
				state.read_local(position.checked_rem(local).ok_or(crate::Error::Overflow)?)?;
			put(&mut response, 0, value.re.to_bits())?;
			put(&mut response, 1, value.im.to_bits())?;
		}
		if active {
			transfer(lane, rank, peer, processor, &mut response)?;
		}
		if rank == processor && active {
			result = Complex64::new(
				f64::from_bits(get(&response, 0)?),
				f64::from_bits(get(&response, 1)?),
			);
		}
	}
	Ok(result)
}
fn remote_write(
	lane: &mut MpiCollectiveLane<'_>,
	rank: usize,
	parts: usize,
	processor: usize,
	local: usize,
	state: &mut RoutingState<'_, '_, '_>,
	output: Option<(usize, Complex64)>,
) -> crate::Result<()> {
	for peer in 0..parts {
		let mut packet = [0u8; 24];
		put(&mut packet, 0, u64::MAX)?;
		if rank == processor {
			let (index, value) =
				output.ok_or(crate::Error::Value("missing matching write value"))?;
			if index.checked_div(local) == Some(peer) {
				put(
					&mut packet,
					0,
					u64::try_from(index).map_err(|_| crate::Error::Overflow)?,
				)?;
				put(&mut packet, 1, value.re.to_bits())?;
				put(&mut packet, 2, value.im.to_bits())?;
			}
		}
		transfer(lane, rank, processor, peer, &mut packet)?;
		if rank == peer && get(&packet, 0)? != u64::MAX {
			let index = usize::try_from(get(&packet, 0)?).map_err(|_| crate::Error::Overflow)?;
			if index.checked_div(local) != Some(peer) {
				return Err(crate::Error::Value("matching write outside owner"));
			}
			let value = Complex64::new(
				f64::from_bits(get(&packet, 1)?),
				f64::from_bits(get(&packet, 2)?),
			);
			state.write_local(
				index.checked_rem(local).ok_or(crate::Error::Overflow)?,
				value,
			)?;
		}
	}
	Ok(())
}
impl<'env, 'comm, 'runtime> PreparedMatching<'env, 'comm, 'runtime> {
	pub(crate) const fn native_accounted_bytes(&self) -> usize {
		self.scratch.inner.accounted_bytes()
	}
	/// The sequence number of the step that prepared this unitary.
	#[must_use]
	pub const fn identity(&self) -> Sequence {
		self.id
	}
	/// Collective execution context used by this prepared unitary.
	#[must_use]
	pub const fn environment(&self) -> &'env CollectiveEnvironment<'comm, 'runtime> {
		self.environment
	}

	#[must_use]
	pub fn targets(&self) -> &[usize] {
		&self.layout.targets
	}
	#[must_use]
	pub const fn num_qubits(&self) -> QubitCount {
		self.layout.count
	}
	#[must_use]
	pub const fn shard(&self) -> &MatchingShard {
		&self.shard
	}
	/// Native deployment of the independently owned permutation scratch register.
	#[must_use]
	pub const fn scratch_deployment(&self) -> crate::RegisterDeployment {
		self.scratch.deployment()
	}

	/// Apply the identical whole matching unitary or adjoint with outer controls.
	/// Pair requests and replies have fixed bounded storage; coefficient records
	/// remain on their original-source owner, even when state partitions differ.
	/// # Errors
	/// Rejects mismatched calls or excessive concurrent node storage collectively before mutation.
	pub fn apply_scalar(
		&mut self,
		register: &mut CollectiveRegister<'_, '_, '_>,
		adjoint: bool,
		outer_mask: usize,
		outer_value: usize,
	) -> Result<()> {
		let environment = self.environment;
		Ok(
			environment.step(Operation::MatchingApplyScalar, &[], |step| {
				let entry = self.admit_entry(step, register, adjoint, outer_mask, outer_value)?;
				step.commit(entry, |(positions, outcomes), effect| {
					self.apply_native(
						register,
						adjoint,
						(outer_mask, outer_value),
						&positions,
						&outcomes,
						&mut effect.lane(),
					)
				})
			})?,
		)
	}
	#[must_use]
	pub const fn last_statistics(&self) -> RoutingStatistics {
		self.statistics
	}
	/// Apply the whole unitary using bounded native-owner batches and indexed native
	/// transfers. All packet/state/coefficient storage remains local or bounded.
	/// # Errors
	/// Rejects inconsistent calls, invalid controls or excessive concurrent node storage before mutation.
	pub fn apply(
		&mut self,
		register: &mut CollectiveRegister<'_, '_, '_>,
		adjoint: bool,
		outer_mask: usize,
		outer_value: usize,
	) -> Result<()> {
		let environment = self.environment;
		self.statistics = environment.step(Operation::MatchingApply, &[], |step| {
			let entry = self.admit_entry(step, register, adjoint, outer_mask, outer_value)?;
			step.commit(entry, |(positions, outcomes), effect| {
				self.layout
					.hadamards(&mut register.inner, &positions, &outcomes)?;
				let state = RoutingState::stage(&mut register.inner, &mut self.scratch.inner)?;
				let mut execution = BatchExecution {
					layout: &self.layout,
					shard: &self.shard,
					state,
					adjoint,
					outer_mask,
					outer_value,
				};
				let statistics = self.routing.apply(&mut effect.lane(), &mut execution)?;
				execution.state.commit()?;
				self.layout
					.hadamards(&mut register.inner, &positions, &outcomes)?;
				Ok::<_, crate::Error>(statistics)
			})
		})?;
		Ok(())
	}

	/// Modeled native allocation plus actual owned sparse/target/router capacities.
	/// # Errors
	/// Rejects retained-byte overflow.
	pub fn retained_bytes(&self) -> Result<usize> {
		self.native_accounted_bytes()
			.checked_add(self.reservation.bytes())
			.and_then(|n| n.checked_add(self.routing_reservation.bytes()))
			.ok_or(crate::Error::Overflow)
			.map_err(Into::into)
	}
	/// MPI-free validation used before entering any child collective lane.
	pub(crate) fn validate_apply_locally(
		&self,
		register: &CollectiveRegister<'_, '_, '_>,
		mask: usize,
		value: usize,
	) -> crate::Result<super::MatchingExecutionCost> {
		if !std::ptr::eq(register.environment, self.environment)
			|| register.num_qubits() != self.layout.count
			|| register.deployment().nodes() != self.shard.partition().count()
		{
			return Err(crate::Error::Value("matching register owner or deployment"));
		}
		if self.layout.header.color_qubits > 0 && register.deployment().local_amplitudes() < 2 {
			return Err(crate::Error::Unsupported(
				"matching color Hadamards require two local amplitudes",
			));
		}
		if self.scratch.deployment().local_amplitudes() != register.deployment().local_amplitudes()
		{
			return Err(crate::Error::Value("matching staging partition length"));
		}
		self.layout.controls(mask, value)?;
		super::MatchingExecutionCost::admit(
			self.layout.count.dimension(),
			self.shard.partition().count(),
			self.layout.flag()?,
			self.layout.count.get(),
			self.layout.header.color_qubits,
			self.layout.header.record_count,
		)
	}
	/// Which prepared unitary runs on which register, in which direction and under
	/// which controls, is a common input.
	fn admit_entry(
		&self,
		step: &mut MatchingStep<'_, '_, '_>,
		register: &CollectiveRegister<'_, '_, '_>,
		adjoint: bool,
		outer_mask: usize,
		outer_value: usize,
	) -> crate::Result<(Vec<i32>, Vec<i32>)> {
		self.validate_apply_locally(register, outer_mask, outer_value)?;
		let (positions, outcomes) = self.layout.controls(outer_mask, outer_value)?;
		let mut controls = [0u8; 40];
		for (index, word) in [
			self.id.get(),
			register.id.get(),
			u64::from(adjoint),
			u64::try_from(outer_mask).map_err(|_| crate::Error::Overflow)?,
			u64::try_from(outer_value).map_err(|_| crate::Error::Overflow)?,
		]
		.into_iter()
		.enumerate()
		{
			put(&mut controls, index, word)?;
		}
		step.require_equal(&controls);
		admit_node_peak(
			step,
			self.environment.resources.allocated_bytes(),
			self.environment.node_placement(),
		)?;
		Ok((positions, outcomes))
	}

	/// Collectively admit owner, mapping and current simultaneous node storage without mutation.
	/// Execution ceilings are for the optimized batched path in either direction.
	/// # Errors
	/// Rejects inconsistent calls, budgets and checked resource overflow before mutation.
	pub fn admit_apply(
		&self,
		register: &CollectiveRegister<'_, '_, '_>,
		adjoint: bool,
		outer_mask: usize,
		outer_value: usize,
	) -> Result<super::MatchingExecutionCost> {
		Ok(self
			.environment
			.step(Operation::MatchingAdmitApply, &[], |step| {
				self.admit_entry(step, register, adjoint, outer_mask, outer_value)?;
				let cost = super::MatchingExecutionCost::admit(
					self.layout.count.dimension(),
					self.shard.partition().count(),
					self.layout.flag()?,
					self.layout.count.get(),
					self.layout.header.color_qubits,
					self.layout.header.record_count,
				)?;
				step.commit(cost, |cost, _| Ok::<_, crate::Error>(cost))
			})?)
	}

	fn apply_native(
		&mut self,
		register: &mut CollectiveRegister<'_, '_, '_>,
		adjoint: bool,
		outer: (usize, usize),
		positions: &[i32],
		outcomes: &[i32],
		lane: &mut MpiCollectiveLane<'_>,
	) -> crate::Result<()> {
		let rank = self.shard.partition().index();
		let parts = self.shard.partition().count();
		let local = register.deployment().local_amplitudes();
		self.layout
			.hadamards(&mut register.inner, positions, outcomes)?;
		let mut state = RoutingState::stage(&mut register.inner, &mut self.scratch.inner)?;
		let flag = self.layout.flag()?;
		for basis in 0..self.layout.count.dimension() {
			if basis & flag != 0 || basis & outer.0 != outer.1 {
				continue;
			}
			let system = self.layout.extract(basis, self.layout.system_range())?;
			let color = self.layout.extract(basis, self.layout.color_range())?;
			let processor = system.checked_rem(parts).ok_or(crate::Error::Overflow)?;
			let column = if rank == processor {
				Some(
					self.shard
						.record(color, system)
						.map(|record| record.column())
						.map_err(|_| crate::Error::Value("matching local coefficient"))?,
				)
			} else {
				None
			};
			let routed = column
				.map(|column| self.layout.replace_system(basis, column.destination))
				.transpose()?;
			let input = if adjoint {
				routed
			} else {
				(rank == processor).then_some(basis)
			};
			let first = remote_read(lane, rank, parts, processor, local, &state, input)?;
			let second = remote_read(
				lane,
				rank,
				parts,
				processor,
				local,
				&state,
				input.map(|index| index | flag),
			)?;
			let result = column.map(|column| column.rotate([first, second], adjoint));
			let output = if adjoint {
				(rank == processor).then_some(basis)
			} else {
				routed
			};
			remote_write(
				lane,
				rank,
				parts,
				processor,
				local,
				&mut state,
				output.zip(result.map(|pair| pair[0])),
			)?;
			remote_write(
				lane,
				rank,
				parts,
				processor,
				local,
				&mut state,
				output
					.map(|index| index | flag)
					.zip(result.map(|pair| pair[1])),
			)?;
		}
		state.commit()?;
		self.layout
			.hadamards(&mut register.inner, positions, outcomes)
	}
}
