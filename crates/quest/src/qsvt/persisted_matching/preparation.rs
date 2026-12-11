//! Consuming collectively admitted handoff to the existing fused native owner.
use super::{LoadedMatching, LoadedMatchingResource, PersistenceError, Result};
use crate::{
	MemoryBudget, QubitCount,
	collective::{CollectiveEnvironment, ExecutionContext, NodePlacement, Operation, Step},
	qsvt::matching::collective::PreparedMatching,
};
use quest_qsvt::NumericalPolicy;
/// Independent source conversion and whole-live native preparation limits.
/// Node placement comes from the environment.
#[derive(Clone, Copy, Debug)]
pub struct PersistedPreparationLimits {
	pub max_local_records: usize,
	pub max_bytes: usize,
	pub max_constructor_work: usize,
	pub max_application_payload_bytes: usize,
	pub policy: NumericalPolicy,
}
impl Default for PersistedPreparationLimits {
	fn default() -> Self {
		Self {
			max_local_records: 1_048_576,
			max_bytes: 268_435_456,
			max_constructor_work: 1_073_741_824,
			max_application_payload_bytes: 1_073_741_824,
			policy: NumericalPolicy::default(),
		}
	}
}
/// Successful handoff accounting; native allocation and wire scopes remain separate.
#[derive(Clone, Copy, Debug)]
pub struct PersistedPreparationResources {
	pub loaded_source_bytes: usize,
	pub snapshot_bytes: usize,
	pub target_bytes: usize,
	pub control_stack_allowance: usize,
	/// Conservative whole-stage admitted rank cap, not a measured peak.
	pub rank_peak_bytes: usize,
	/// Planned maximum including source/clone/descriptor and native requested scratch.
	pub planned_rank_peak_bytes: usize,
	pub node_peak_bytes: usize,
	pub native_preparation_scratch_bytes: usize,
	pub constructor_work: usize,
	pub application_payload_bytes: usize,
	pub local_records: usize,
	pub manifest_sha256: [u8; 32],
	pub native_source_identity: u64,
	pub native_construction_identity: u64,
}
const STACK_ALLOWANCE: usize = 16_384;
fn add(a: usize, b: usize) -> Result<usize> {
	Ok(a.checked_add(b).ok_or(crate::Error::Overflow)?)
}
fn mul(a: usize, b: usize) -> Result<usize> {
	Ok(a.checked_mul(b).ok_or(crate::Error::Overflow)?)
}
fn work(records: usize, parts: usize, width: usize) -> Result<usize> {
	let next = add(records, 1)?;
	let logarithm = usize::try_from(
		next.checked_next_power_of_two()
			.ok_or(crate::Error::Overflow)?
			.ilog2(),
	)
	.map_err(|_| crate::Error::Overflow)?;
	add(
		add(
			mul(
				mul(256, next)?,
				add(add(add(parts, logarithm)?, width)?, 16)?,
			)?,
			mul(512, parts)?,
		)?,
		add(
			4096,
			mul(
				records,
				mul(
					if parts == 1 { 2 } else { 1 },
					quest_qsvt::record_fingerprint_work(7)?,
				)?,
			)?,
		)?,
	)
}
fn payload(records: usize, parts: usize) -> Result<usize> {
	mul(
		parts.checked_sub(1).ok_or(crate::Error::Overflow)?,
		add(add(mul(24, records)?, mul(128, parts)?)?, 16_384)?,
	)
}
fn source_bytes(data: &super::Data) -> Result<usize> {
	let actual = add(
		add(
			mul(
				data.records.capacity(),
				size_of::<quest_qsvt::matching_resource::ResourceMatchingRecord>(),
			)?,
			mul(data.reverse.capacity(), size_of::<super::ReverseRecord>())?,
		)?,
		add(size_of::<super::Data>(), mul(2, size_of::<usize>())?)?,
	)?;
	Ok(actual.max(data.common_bytes))
}
struct Frame {
	bytes: [u8; 1024],
	len: usize,
}
impl Frame {
	fn push(&mut self, bytes: &[u8]) -> Result<()> {
		let end = add(self.len, bytes.len())?;
		self.bytes
			.get_mut(self.len..end)
			.ok_or(PersistenceError::Collective("persisted metadata frame"))?
			.copy_from_slice(bytes);
		self.len = end;
		Ok(())
	}
	fn word(&mut self, n: u64) -> Result<()> {
		self.push(&n.to_le_bytes())
	}
}
fn frame(
	data: &super::Data,
	count: QubitCount,
	targets: &[usize],
	limits: PersistedPreparationLimits,
) -> Result<Frame> {
	let mut frame = Frame {
		bytes: [0; 1024],
		len: 0,
	};
	frame.word(1)?;
	for n in super::header_words(data.header)? {
		frame.word(n)?;
	}
	frame.push(&data.manifest_identity)?;
	for n in [
		count.get(),
		targets.len(),
		limits.max_local_records,
		limits.max_bytes,
		limits.max_constructor_work,
		limits.max_application_payload_bytes,
		limits.policy.max_bytes,
	] {
		frame.word(super::word(n)?)?;
	}
	for &n in targets {
		frame.word(super::word(n)?)?;
	}
	Ok(frame)
}
fn check_bytes(bytes: usize, limit: usize) -> Result<()> {
	if bytes > limit {
		return Err(crate::Error::Budget {
			requested: bytes,
			available: limit,
		}
		.into());
	}
	Ok(())
}
/// This rank's live peak must fit its cap; the most loaded rank's, its node.
fn peak(
	step: &mut Step<'_, CollectiveEnvironment<'_, '_>>,
	environment: &CollectiveEnvironment<'_, '_>,
	extra: usize,
	limit: usize,
	placement: NodePlacement,
) -> Result<usize> {
	let local = add(environment.resources.allocated_bytes(), extra)?;
	check_bytes(local, limit)?;
	let maximum = step.agree_max(local)?;
	check_bytes(
		mul(maximum, placement.ranks_per_node)?,
		placement.node_budget.bytes(),
	)?;
	Ok(maximum)
}
fn native_error(error: crate::qsvt::Error) -> PersistenceError {
	match error {
		crate::qsvt::Error::Runtime(error) => PersistenceError::Runtime(error),
		crate::qsvt::Error::Model(error) => PersistenceError::Model(error),
		_ => PersistenceError::Collective("native preparation failure"),
	}
}
impl LoadedMatchingResource {
	/// Consume an exclusively owned persisted snapshot into the existing CPU/MPI owner.
	///
	/// All ranks call in common order. Other resource or `LoadedMatching` aliases reject
	/// collectively; a cloned scalar recipe is independent. Loading guards remain caller-owned
	/// through this handoff. This method charges source, clone, target and native overlap
	/// in addition to those guards; temporary duplication is deliberate. Release the
	/// caller's guard only when its separately owned loading resources have dropped.
	/// Native MPI failure retains the underlying job-abort contract, not recoverability.
	/// # Errors
	/// Rejects aliases, mismatched source/layout/policy, caught conversion panic and
	/// constructor work, application-payload, whole-live rank/node or native budgets.
	#[allow(
		clippy::too_many_lines,
		reason = "Linear source ownership, capacity admission and collective handoff boundaries remain visible together"
	)]
	pub fn into_prepared_matching<'env, 'comm, 'runtime>(
		self,
		environment: &'env CollectiveEnvironment<'comm, 'runtime>,
		count: QubitCount,
		targets: Vec<usize>,
		limits: PersistedPreparationLimits,
	) -> Result<(
		PreparedMatching<'env, 'comm, 'runtime>,
		PersistedPreparationResources,
	)> {
		let placement = environment.node_placement();
		let admitted = environment.step(Operation::PreparePersistedMatching, &[], |step| {
			let (rank, parts) = (step.rank(), step.ranks());
			self.data.header.validate()?;
			if environment.resources.capabilities().gpu
				|| self.data.rank != rank
				|| self.data.parts != parts
				|| targets.len() > count.get()
				|| targets.len() != self.data.header.num_qubits()?
				|| self.data.records.len() > limits.max_local_records
				|| self.data.records.len() > self.data.header.record_count
			{
				return Err(PersistenceError::Collective(
					"persisted preparation shape/ownership",
				));
			}
			let constructor_work = work(self.data.header.record_count, parts, count.get())?;
			if constructor_work > limits.max_constructor_work {
				return Err(PersistenceError::Collective("persisted constructor work"));
			}
			let application_payload = payload(self.data.header.record_count, parts)?;
			if application_payload > limits.max_application_payload_bytes {
				return Err(PersistenceError::Collective(
					"persisted application payload",
				));
			}
			let source = source_bytes(&self.data)?;
			let snapshot = add(
				mul(
					self.data.records.len(),
					size_of::<quest_qsvt::MatchingColumn>(),
				)?,
				size_of::<quest_qsvt::MatchingShard>(),
			)?;
			check_bytes(add(source, snapshot)?, limits.policy.max_bytes)?;
			let target_bytes = mul(targets.capacity(), size_of::<usize>())?;
			let mut occupied = 0usize;
			for &target in &targets {
				if target >= count.get() {
					return Err(PersistenceError::Collective("persisted target width"));
				}
				let bit = 1usize
					.checked_shl(u32::try_from(target).map_err(|_| crate::Error::Overflow)?)
					.ok_or(crate::Error::Overflow)?;
				if occupied & bit != 0 {
					return Err(PersistenceError::Collective("persisted target overlap"));
				}
				occupied |= bit;
			}
			let native_scratch = crate::qsvt::matching::collective::preparation_scratch_bytes(
				count,
				parts,
				self.data.records.len(),
			)?;
			let rank_limit = limits
				.max_bytes
				.min(environment.resources.memory_budget().bytes());
			// A native node ceiling also enforces this bridge's rank cap at every later
			// actual-capacity boundary, not merely at the initial requested-size estimate.
			let ranks_per_node = placement.ranks_per_node(parts);
			let effective = NodePlacement {
				ranks_per_node,
				node_budget: MemoryBudget::new(
					placement
						.node_budget
						.bytes()
						.min(mul(rank_limit, ranks_per_node)?),
				),
			};
			let rank_cap = rank_limit.min(
				effective
					.node_budget
					.bytes()
					.checked_div(ranks_per_node)
					.ok_or(crate::Error::Overflow)?,
			);
			let common = frame(&self.data, count, &targets, limits)?;
			step.require_equal(
				common
					.bytes
					.get(..common.len)
					.ok_or(PersistenceError::Collective("persisted frame range"))?,
			);
			let planned = add(add(add(source, snapshot)?, target_bytes)?, STACK_ALLOWANCE)?;
			let native_descriptor = add(add(snapshot, target_bytes)?, 4096)?;
			let extra = add(add(planned, native_descriptor)?, native_scratch)?;
			let before = peak(step, environment, extra, rank_limit, effective)?;
			let mut temporary = environment.resources.reserve(planned)?;
			let Self { data } = self;
			let data = std::sync::Arc::try_unwrap(data)
				.map_err(|_| PersistenceError::Collective("persisted source alias"))?;
			let mut columns = super::reserve::<quest_qsvt::MatchingColumn>(data.records.len())?;
			let snapshot = add(
				mul(columns.capacity(), size_of::<quest_qsvt::MatchingColumn>())?,
				size_of::<quest_qsvt::MatchingShard>(),
			)?;
			check_bytes(add(source, snapshot)?, limits.policy.max_bytes)?;
			temporary.resize(add(
				add(add(source, snapshot)?, target_bytes)?,
				STACK_ALLOWANCE,
			)?)?;
			let native_descriptor = add(add(snapshot, target_bytes)?, 4096)?;
			let extra = add(native_descriptor, native_scratch)?;
			let after = peak(step, environment, extra, rank_limit, effective)?;
			columns.extend(data.records.iter().map(|r| r.column));
			let shard = quest_qsvt::MatchingShard::from_parts(
				data.header,
				data.rank,
				data.parts,
				columns,
				limits.policy,
			)?;
			let descriptor = quest_qsvt::EncodingDescriptor::from_matching_header(shard.header())?;
			// These are conservative admitted whole-stage caps, not a measured high-water
			// mark. Native preparation audits its actual temporary/routing capacities too.
			let resources = PersistedPreparationResources {
				loaded_source_bytes: source,
				snapshot_bytes: snapshot,
				target_bytes,
				control_stack_allowance: STACK_ALLOWANCE,
				planned_rank_peak_bytes: before.max(after),
				rank_peak_bytes: rank_cap,
				node_peak_bytes: effective.node_budget.bytes(),
				native_preparation_scratch_bytes: native_scratch,
				constructor_work,
				application_payload_bytes: application_payload,
				local_records: data.records.len(),
				manifest_sha256: data.manifest_identity,
				native_source_identity: descriptor.source_identity,
				native_construction_identity: descriptor.construction_identity,
			};
			step.commit(
				(shard, effective, resources, data, temporary),
				|admitted, _| Ok(admitted),
			)
		});
		let (shard, effective, resources, data, temporary) = admitted?;
		// Native preparation is a step of its own.
		let prepared = environment
			.prepare_matching_placed(shard, count, targets, effective)
			.map_err(native_error)?;
		drop(data);
		drop(temporary);
		Ok((prepared, resources))
	}
}

impl LoadedMatching {
	/// Consume the verified source into native execution, discarding its scalar replay recipe.
	/// # Errors
	/// Preserves the same ownership, metadata, byte and native admission checks as
	/// [`LoadedMatchingResource::into_prepared_matching`].
	pub fn into_prepared_matching<'env, 'comm, 'runtime>(
		self,
		environment: &'env CollectiveEnvironment<'comm, 'runtime>,
		count: QubitCount,
		targets: Vec<usize>,
		limits: PersistedPreparationLimits,
	) -> Result<(
		PreparedMatching<'env, 'comm, 'runtime>,
		PersistedPreparationResources,
	)> {
		LoadedMatchingResource { data: self.data }.into_prepared_matching(
			environment,
			count,
			targets,
			limits,
		)
	}
}
