//! Whole matching unitaries using owned coefficient shards and local native states.
use super::batched::{BatchExecution, RoutingWorkspace};
use super::{MatchingAdmission, MatchingContext, MatchingLayout, staging::RoutingState};
use crate::qsvt::{
	Result,
	source_transform::{
		Controls, ExecutionLimits, PreparedSource, RoutingTelemetry,
		part::{Admission, Part, PartRegister, admit_call},
	},
};
use crate::{
	Complex64, QubitCount, Register, RegisterDeployment, StateVector,
	collective::{
		CollectiveEnvironment, CollectiveRegister, Effect, ExecutionContext, MpiCollectiveLane,
		NativeRegister, NodePlacement, Operation, Sequence, Step,
	},
	environment::Reservation,
	preparation::{Measured, RunToken, Stamp},
};
use quest_qsvt::canonical::Canonical;
use quest_qsvt::matching::{CyclicPartition, FrozenMatchingRecord, MatchingShard, RecordCoverage};
use quest_qsvt::replay::EncodingDescriptor;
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
		.map_err(|_| crate::Error::Value("matching payload differs from its header"))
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
	admit_rank_peak(step, resources, peak, placement)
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
		.and_then(|n| n.checked_add(quest_qsvt::matching::RECORD_FINGERPRINT_SCRATCH_BYTES))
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
	admit_rank_peak(step, resources, peak, placement)
}

/// A peak this rank only predicts must fit its budget; the most loaded rank's, its node.
fn admit_rank_peak(
	step: &mut MatchingStep<'_, '_, '_>,
	resources: &crate::environment::RuntimeResources,
	peak: usize,
	placement: NodePlacement,
) -> crate::Result<()> {
	if peak > resources.memory_budget().bytes() {
		return Err(crate::Error::Budget {
			requested: peak,
			available: resources.memory_budget().bytes(),
		});
	}
	let node_peak = step.agree_max(peak)?;
	placement.admit_node_peak(node_peak, step.ranks())
}

/// The matching unitary prepared over MPI: a prepared source.
///
/// This rank owns only its immutable coefficient partition, the matching header, the
/// mapped targets, bounded routing buffers and one local scratch state partition for
/// the permutation's output.
pub struct PreparedMatching<'env, 'comm, 'runtime> {
	environment: &'env CollectiveEnvironment<'comm, 'runtime>,
	scratch: Register<'env, StateVector>,
	shard: Measured<'env, MatchingShard>,
	layout: MatchingLayout<'env>,
	routing: Measured<'env, RoutingWorkspace>,
	stamp: Stamp<'env>,
	limits: ExecutionLimits,
	id: Sequence,
}
impl<'comm, 'runtime> MatchingContext for CollectiveEnvironment<'comm, 'runtime> {
	type Matching<'r>
		= PreparedMatching<'r, 'comm, 'runtime>
	where
		Self: 'r;
}
impl<'comm, 'runtime> CollectiveEnvironment<'comm, 'runtime> {
	/// Admit scalar identity, local shard ownership and global permutation closure,
	/// then allocate the owned scratch state: one collective step.
	///
	/// No circuit is retained. Scratch owns one additional native state partition.
	/// Simultaneous node storage is bounded by the environment's node placement.
	/// `limits` govern this matching's standalone applies; a transform or weighted sum
	/// that owns it checks its own.
	/// # Errors
	/// Rejects inconsistent headers/layouts/limits, malformed shards, GPU execution or
	/// budgets collectively.
	pub fn prepare_matching(
		&self,
		shard: MatchingShard,
		count: QubitCount,
		targets: Vec<usize>,
		limits: ExecutionLimits,
	) -> Result<PreparedMatching<'_, 'comm, 'runtime>> {
		self.prepare_matching_in(
			shard,
			|_| Ok((count, targets)),
			limits,
			self.node_placement(),
		)
	}
	/// Prepare in the layout made from the shard's descriptor, so that a layout only one
	/// rank fails to make is still a rejection. A caller that enforces a tighter rank cap
	/// passes a placement narrower than the environment's.
	pub(crate) fn prepare_matching_in(
		&self,
		shard: MatchingShard,
		layout: impl FnOnce(&EncodingDescriptor) -> Result<(QubitCount, Vec<usize>)>,
		limits: ExecutionLimits,
		placement: NodePlacement,
	) -> Result<PreparedMatching<'_, 'comm, 'runtime>> {
		let resources = &self.resources;
		self.step(Operation::PrepareMatching, &[], |step| {
			let parts = step.ranks();
			if resources.capabilities().gpu
				|| shard.partition().index() != step.rank()
				|| shard.partition().count() != parts
			{
				return Err(
					crate::Error::Value("matching shard ownership or CPU deployment").into(),
				);
			}
			let header = shard.header();
			let descriptor = EncodingDescriptor::from_matching_header(header)?;
			let (count, targets) = layout(&descriptor)?;
			let layout = MatchingLayout::new(resources, header, descriptor, count, targets)?;
			step.require_equal_with(|sink| {
				header.encode(&mut |bytes: &[u8]| sink.write_bytes(bytes));
				limits.encode(sink);
				sink.write_word(count.get());
				for &target in &*layout.targets {
					sink.write_word(target);
				}
			});
			let shard = Measured::owned(resources, shard)?;
			admit_peak(step, resources, &shard, count, placement)?;
			let mut validation = resources.reserve(
				shard
					.records()
					.len()
					.checked_mul(size_of::<(usize, usize)>())
					.and_then(|n| {
						n.checked_add(quest_qsvt::matching::RECORD_FINGERPRINT_SCRATCH_BYTES)
					})
					.ok_or(crate::Error::Overflow)?,
			)?;
			admit_coverage(step, &shard)?;
			admit_permutation(step, &shard, resources, &mut validation, count, placement)?;
			drop(validation);
			let routing =
				Measured::new(resources, RoutingWorkspace::bytes()?, RoutingWorkspace::new)?;
			let scratch = self.admit_state_vector_local(count, parts)?;
			let peak = step.agree_max(resources.allocated_bytes())?;
			placement.admit_node_peak(peak, parts)?;
			step.commit(
				(shard, layout, routing, scratch),
				|(shard, layout, routing, scratch), effect| {
					Ok(PreparedMatching {
						environment: self,
						scratch: Register::allocate_admitted(scratch, count)?,
						shard,
						layout,
						routing,
						stamp: Stamp::state_vector(resources, count.get()),
						limits,
						id: effect.sequence(),
					})
				},
			)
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
impl<'env> PreparedSource<'env> for PreparedMatching<'env, '_, '_> {
	fn num_qubits(&self) -> QubitCount {
		self.layout.count
	}
	fn targets(&self) -> &[usize] {
		&self.layout.targets
	}
	fn descriptor(&self) -> &EncodingDescriptor {
		&self.layout.descriptor
	}
	fn retained_bytes(&self) -> Result<usize> {
		Ok([
			self.scratch.accounted_bytes(),
			self.layout.targets.bytes(),
			self.shard.bytes(),
			self.routing.bytes(),
		]
		.into_iter()
		.try_fold(0_usize, usize::checked_add)
		.ok_or(crate::Error::Overflow)?)
	}
}
impl<'env, 'comm, 'runtime> Part<'env> for PreparedMatching<'env, 'comm, 'runtime> {
	type Context = CollectiveEnvironment<'comm, 'runtime>;
	type Admitted = MatchingAdmission<'env>;
	const ADMIT: Operation = Operation::MatchingAdmit;
	const APPLY: Operation = Operation::MatchingApply;

	fn context(&self) -> &'env Self::Context {
		self.environment
	}
	fn stamp(&self) -> &Stamp<'env> {
		&self.stamp
	}
	fn identity(&self) -> Sequence {
		self.id
	}
	fn limits(&self) -> &ExecutionLimits {
		&self.limits
	}
	fn admit_locally(
		&self,
		deployment: RegisterDeployment,
		adjoint: bool,
		controls: Controls,
	) -> Result<Admission<MatchingAdmission<'env>>> {
		if self.scratch.deployment().local_amplitudes() != deployment.local_amplitudes() {
			return Err(crate::Error::Value("matching staging partition length").into());
		}
		self.layout
			.admit(&self.environment.resources, deployment, adjoint, controls)
	}
	/// Bounded native-owner batches over indexed native transfers: all packet, state and
	/// coefficient storage remains local or bounded.
	fn apply_admitted<'r>(
		&mut self,
		effect: &mut Effect<'_, Self::Context>,
		token: &RunToken<'_>,
		register: &mut PartRegister<'r, 'env, Self>,
		admitted: &MatchingAdmission<'env>,
	) -> Result<RoutingTelemetry>
	where
		Self::Context: 'r,
	{
		debug_assert!(
			self.stamp.accepts(token) && token.is_for(register.shape()),
			"a matching runs only on the register its run admission admitted"
		);
		let register = effect.register(register);
		self.layout.hadamards(register, admitted)?;
		let mut execution = BatchExecution {
			layout: &self.layout,
			shard: &self.shard,
			state: RoutingState::stage(register, &mut self.scratch)?,
			admitted,
		};
		let statistics = self
			.routing
			.scratch()
			.apply(&mut effect.lane(), &mut execution)?;
		execution.state.commit()?;
		self.layout.hadamards(register, admitted)?;
		Ok(RoutingTelemetry::matching(statistics))
	}
}
impl PreparedMatching<'_, '_, '_> {
	#[must_use]
	pub fn shard(&self) -> &MatchingShard {
		&self.shard
	}
	/// Native deployment of the independently owned permutation scratch register.
	#[must_use]
	pub const fn scratch_deployment(&self) -> RegisterDeployment {
		self.scratch.deployment()
	}
}
impl<'comm, 'runtime> PreparedMatching<'_, 'comm, 'runtime> {
	/// Apply the identical unitary or adjoint one basis state at a time, over scalar
	/// reads and writes: an independent verifier of the fused [`PreparedSource::apply`]
	/// (ADR-0002), in a collective step of its own. A transform never runs it.
	///
	/// Pair requests and replies have fixed bounded storage; coefficient records
	/// remain on their original-source owner, even when state partitions differ.
	/// # Errors
	/// A rejection, as for [`PreparedSource::admit`], with the register unchanged.
	pub fn apply_scalar(
		&mut self,
		register: &mut CollectiveRegister<'_, 'comm, 'runtime>,
		adjoint: bool,
		controls: Controls,
	) -> Result<()> {
		self.environment
			.step(Operation::MatchingApplyScalar, &[], |step| {
				let call = admit_call(self, step, register, adjoint, controls)?;
				step.commit(call, |(_token, admission), effect| {
					let mut lane = effect.lane();
					Ok(self.apply_native(&mut register.inner, &admission.admitted, &mut lane)?)
				})
			})
	}

	fn apply_native(
		&mut self,
		register: &mut Register<'_, StateVector>,
		admitted: &MatchingAdmission<'_>,
		lane: &mut MpiCollectiveLane<'_>,
	) -> crate::Result<()> {
		let (adjoint, controls) = (admitted.adjoint, admitted.controls);
		let rank = self.shard.partition().index();
		let parts = self.shard.partition().count();
		let local = register.deployment().local_amplitudes();
		self.layout.hadamards(register, admitted)?;
		let mut state = RoutingState::stage(register, &mut self.scratch)?;
		let flag = self.layout.flag()?;
		for basis in 0..self.layout.count.dimension() {
			if basis & flag != 0 || basis & controls.mask() != controls.value() {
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
		self.layout.hadamards(register, admitted)
	}
}
