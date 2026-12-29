//! The ledger collects typed requests, admits them against one budget and
//! materializes native handles in request order (ADR-0014).

mod budget;
mod gates;
mod matrices;

use budget::Estimate;
pub(super) use budget::{Budget, Kind};
pub(super) use gates::GateRequests;
pub use matrices::MatrixId;
pub(super) use matrices::MatrixPool;
pub use matrices::ProfileMatrices;
use matrices::{MatrixVariants, Source};

use super::oracle::{OracleBodies, OracleCache};
use crate::{
	Error, Register, RegisterKind, Result,
	environment::{Reservation, RuntimeResources},
	error::BackendResult,
	execution::{self, ChannelUpload, MatrixDispatch, MatrixUpload},
	values::{bytes_for, matrix_buffer},
};
use cxx::UniquePtr;
use quest_compile::{
	GateAction, KrausChannel, NumericalOperator, OracleFragment,
	dispatch_recipe::{GateDecomposition, GateRecipeLibrary},
	language::{
		quantum::RetainedStorage, routine::BoundInvocation, semantic::CompileLimits,
		vm::QuantumControl,
	},
};
use std::collections::BTreeMap;

/// What preparation admission reads from its environment: one snapshot, read once by
/// the caller. A composite passes the same snapshot to every part, and a collective
/// caller agrees the fingerprint across ranks before passing it on. The caller's
/// reservation, not `available`, stays the final word on the budget.
#[derive(Clone, Copy, Debug)]
pub struct PreparationInputs {
	pub(crate) fingerprint: quest_sys::NumericalFingerprint,
	pub(crate) available: usize,
	pub(crate) gpu: bool,
}
impl PreparationInputs {
	/// The same fingerprint, with what the environment has left now. A composite
	/// admits each part over this, after reserving the parts before it, so no part's
	/// walk can allocate the bytes an earlier part already holds.
	#[cfg(any(feature = "qsvt", all(feature = "mpi", quest_native_mpi)))]
	pub(crate) const fn remaining_in(&self, resources: &RuntimeResources) -> Self {
		Self {
			available: available_bytes(resources),
			..*self
		}
	}
	/// The fingerprint as a common input, so collective ranks admit one snapshot.
	#[cfg(any(feature = "qsvt", all(feature = "mpi", quest_native_mpi)))]
	pub(crate) fn fingerprint_bytes(&self) -> [u8; 24] {
		let fingerprint = &self.fingerprint;
		let mut bytes = [0; 24];
		let (rounding, tail) = bytes.split_at_mut(4);
		let (simd, tail) = tail.split_at_mut(8);
		let (epsilon, flags) = tail.split_at_mut(8);
		rounding.copy_from_slice(&fingerprint.rounding_mode.to_le_bytes());
		simd.copy_from_slice(&fingerprint.simd_control.to_le_bytes());
		epsilon.copy_from_slice(&fingerprint.validation_epsilon.to_bits().to_le_bytes());
		flags.copy_from_slice(
			&[
				fingerprint.round_to_nearest,
				fingerprint.flush_to_zero,
				fingerprint.denormals_are_zero,
				fingerprint.underflow_control_supported,
			]
			.map(u8::from),
		);
		bytes
	}
}
impl RuntimeResources {
	/// The one native read preparation admission needs.
	pub(crate) fn preparation_inputs(&self) -> Result<PreparationInputs> {
		Ok(PreparationInputs {
			fingerprint: self.fingerprint()?,
			available: available_bytes(self),
			gpu: self.capabilities().gpu,
		})
	}
	/// The one native read run admission needs; only numerical stamps ask for it.
	#[expect(
		clippy::unused_self,
		reason = "The fingerprint is read through the runtime owner that keeps QuEST initialized"
	)]
	pub(crate) fn fingerprint(&self) -> Result<quest_sys::NumericalFingerprint> {
		quest_sys::get_numerical_fingerprint().context("reading the numerical environment")
	}
}
const fn available_bytes(resources: &RuntimeResources) -> usize {
	resources
		.memory_budget()
		.bytes()
		.saturating_sub(resources.allocated_bytes())
}
/// Numerical policy comes first: an owner whose fingerprint is inadmissible never walks.
pub const fn admit_fingerprint(fingerprint: &quest_sys::NumericalFingerprint) -> Result<()> {
	if !fingerprint.underflow_control_supported
		|| !fingerprint.round_to_nearest
		|| fingerprint.flush_to_zero
		|| fingerprint.denormals_are_zero
	{
		return Err(Error::Unsupported(
			"round-to-nearest with gradual underflow is required",
		));
	}
	Ok(())
}

/// Storage and static occurrences retained by one prepared owner.
///
/// For concurrent owners, add their retained bytes and each library's
/// [live storage](quest_compile::dispatch_recipe::GateRecipeStorage::retained_bytes)
/// once. Keep a storage observer if the library may drop before its owners.
/// Replaying an owner does not change its report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PreparationReport {
	/// Direct static lanes and constant gates in each routine body once,
	/// independent of call count, control profile and direction. Runtime
	/// operands are excluded. Both retained directions of a routine gate
	/// contribute to the distinct decomposition counts below.
	pub static_gates: usize,
	/// Distinct resolved actions held privately by this owner.
	pub private_decompositions: usize,
	/// Distinct resolved actions retained from a caller's library.
	pub shared_decompositions: usize,
	/// Signed matrix descriptors across all uses.
	pub matrix_variants: usize,
	/// Physical native forward and adjoint pairs.
	pub matrix_pairs: usize,
	/// The owner's charge to its environment, including reusable run scratch.
	pub retained_bytes: usize,
}

/// A materialized Kraus map.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ChannelId(usize);
/// The owner's one reset map, so the id carries no index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResetId(());
/// A shared oracle body.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct OracleId(usize);
impl OracleId {
	pub(super) const fn new(index: usize) -> Self {
		Self(index)
	}
	pub(super) const fn index(self) -> usize {
		self.0
	}
}

/// The published map retains the native operators and superoperator.
/// One of the six operator copies is a temporary host transfer.
fn kraus_bytes(channel: &KrausChannel, gpu: bool) -> Result<(usize, usize)> {
	let square = channel
		.dimension()
		.max(2)
		.checked_pow(2)
		.ok_or(Error::Overflow)?;
	let operators = square
		.checked_mul(channel.operators().len())
		.ok_or(Error::Overflow)?;
	let native = square
		.checked_pow(2)
		.and_then(|n| n.checked_mul(if gpu { 8 } else { 4 }))
		.and_then(|n| n.checked_add(operators.checked_mul(5)?))
		.ok_or(Error::Overflow)?;
	let retained = bytes_for(native, 1)?
		.checked_add(size_of::<UniquePtr<quest_sys::KrausMap>>())
		.ok_or(Error::Overflow)?;
	let upload = bytes_for(operators, 1)?
		.checked_add(size_of::<ChannelUpload>())
		.ok_or(Error::Overflow)?;
	Ok((retained, upload))
}
/// The reset map is one two-operator, one-qubit Kraus map.
const RESET_BYTES: usize = 4096;

/// Requests in, ids out. Every request is charged against the snapshot's available
/// bytes as it is made, so the walk's own Rust allocations never outrun the budget.
pub struct Requests<'library> {
	inputs: PreparationInputs,
	width: usize,
	budget: Budget,
	gates: GateRequests<'library>,
	matrices: MatrixVariants,
	sources: RetainedStorage,
	channels: Vec<ChannelUpload>,
	channel_ids: BTreeMap<usize, (ChannelId, KrausChannel)>,
	reset: bool,
	oracles: OracleBodies,
}
impl<'library> Requests<'library> {
	/// Numerical policy is checked first.
	pub(crate) fn new(inputs: &PreparationInputs, width: usize) -> Result<Self> {
		admit_fingerprint(&inputs.fingerprint)?;
		Ok(Self {
			inputs: *inputs,
			width,
			budget: Budget::new(inputs.available),
			gates: GateRequests::default(),
			matrices: MatrixVariants::default(),
			sources: RetainedStorage::for_publication(),
			channels: Vec::new(),
			channel_ids: BTreeMap::new(),
			reset: false,
			oracles: OracleBodies::default(),
		})
	}
	pub(crate) const fn with_library(
		mut self,
		library: Option<&'library mut GateRecipeLibrary>,
	) -> Self {
		self.gates.library = library;
		self
	}
	pub(crate) fn gate(&mut self, action: &GateAction) -> Result<GateDecomposition> {
		self.gates.request(action, &mut self.budget)
	}
	pub(crate) const fn width(&self) -> usize {
		self.width
	}
	#[cfg_attr(
		not(test),
		expect(dead_code, reason = "used by prepared routine profiles at cutover")
	)]
	pub(crate) fn gate_pair(&mut self, action: &GateAction) -> Result<[GateDecomposition; 2]> {
		self.gates.pair(action, &mut self.budget)
	}
	/// A native matrix variant for this control profile. Unitary evidence must meet the
	/// snapshot's validation epsilon.
	pub(crate) fn matrix(
		&mut self,
		matrix: &NumericalOperator,
		profile: &[bool],
	) -> Result<MatrixId> {
		self.matrices.request(
			Source::Standalone(matrix),
			profile,
			self.width,
			&self.inputs,
			&mut self.budget,
		)
	}
	/// A native Kraus map, shared by every request of the same channel.
	pub(crate) fn channel(&mut self, channel: &KrausChannel) -> Result<ChannelId> {
		// The retained clone keeps this nonempty operator slice alive.
		let key = channel.operators().as_ptr().addr();
		if let Some((id, _)) = self.channel_ids.get(&key) {
			return Ok(*id);
		}
		let (retained, upload) = kraus_bytes(channel, self.inputs.gpu)?;
		// Reserve a whole root, then space for splits and partially full nodes.
		let lookup = if self.channel_ids.is_empty() {
			1024
		} else {
			const { 4 * size_of::<(usize, ChannelId, KrausChannel)>() }
		};
		let peak = retained
			.checked_add(upload)
			.and_then(|n| n.checked_add(lookup))
			.and_then(|n| n.checked_add(size_of_val(self.channels.as_slice())))
			.ok_or(Error::Overflow)?;
		self.budget.total_with(peak)?;
		let transfer = ChannelUpload::new(channel)?;
		matrices::reserve_slot(&mut self.channels)?;
		self.budget.charge(Kind::KrausChannel, 1, retained)?;
		self.budget.charge(Kind::NativeUpload, 0, upload)?;
		self.budget.charge(Kind::NativeLookup, 0, lookup)?;
		let id = ChannelId(self.channels.len());
		self.channels.push(transfer);
		self.channel_ids.insert(key, (id, channel.clone()));
		Ok(id)
	}
	/// The owner's one reset map, however many resets ask for it.
	pub(crate) fn reset(&mut self) -> Result<ResetId> {
		if !self.reset {
			self.budget.charge(Kind::ResetMap, 1, RESET_BYTES)?;
			self.reset = true;
		}
		Ok(ResetId(()))
	}
	/// An oracle body reached under this control profile. Discovery records the body
	/// and every profile it reaches through nested calls; its matrix variants are
	/// requested at `admit`, once every profile is known.
	pub(crate) fn oracle(
		&mut self,
		fragment: &OracleFragment,
		profile: &[bool],
	) -> Result<OracleId> {
		self.oracles
			.include(fragment, profile, 1, self.width, &mut self.budget)
	}
	/// Every oracle body a structured program can reach, by capture: the body and
	/// whether the capture is its adjoint. Unreachable captures get no entry.
	pub(crate) fn structured_oracles(
		&mut self,
		num_qubits: usize,
		ssa: &quest_compile::language::ssa::VerifiedProgram,
		oracles: &BTreeMap<usize, OracleFragment>,
	) -> Result<BTreeMap<usize, (OracleId, bool)>> {
		self.oracles
			.structured(num_qubits, ssa, oracles, &mut self.budget)?;
		let mut ids = BTreeMap::new();
		for capture in ssa.reachable_oracles() {
			if let Some(fragment) = oracles.get(capture)
				&& let Some(body) = self.oracles.index(fragment)
			{
				ids.insert(*capture, (body, fragment.is_adjoint()));
			}
		}
		Ok(ids)
	}
	fn source(
		&mut self,
		retain: impl FnOnce(&mut RetainedStorage, usize) -> Result<usize>,
	) -> Result<()> {
		let before = self.sources.index_bytes();
		let bytes = retain(&mut self.sources, self.budget.remaining()?)?;
		let lookup = self
			.sources
			.index_bytes()
			.checked_sub(before)
			.ok_or(Error::Overflow)?;
		self.budget.charge(Kind::NativeLookup, 0, lookup)?;
		self.fixed(bytes)
	}

	pub(crate) fn finite_matrix(
		&mut self,
		matrix: &NumericalOperator,
		signs: &[bool],
	) -> Result<MatrixId> {
		self.sources.retain_matrix(matrix, |retained, lookup| {
			self.matrices.request(
				Source::Finite {
					matrix,
					retained,
					lookup,
				},
				signs,
				self.width,
				&self.inputs,
				&mut self.budget,
			)
		})
	}

	#[cfg_attr(
		not(test),
		expect(dead_code, reason = "used by the finite owner at cutover")
	)]
	pub(crate) fn routine(&mut self, call: &BoundInvocation) -> Result<()> {
		self.source(|sources, storage_bytes| {
			let limits = CompileLimits {
				nodes: usize::MAX,
				storage_bytes,
				..CompileLimits::default()
			};
			let (bytes, _) = call.retain(sources, limits)?;
			Ok(bytes)
		})
	}

	#[cfg_attr(
		not(test),
		expect(dead_code, reason = "used by the finite owner at cutover")
	)]
	pub(crate) fn remaining(&self) -> Result<usize> {
		self.budget.remaining()
	}

	/// Every byte charged so far.
	#[cfg(test)]
	pub(crate) fn charged(&self) -> Result<usize> {
		self.budget.estimate.total()
	}
	/// Grow one retained operation table, admitting its old buffer alongside
	/// its replacement. Tables grow only on the first use of a new slot.
	pub(crate) fn grow<T>(&mut self, table: &mut Vec<T>) -> Result<()> {
		if table.len() == table.capacity() {
			let more = table.len().max(1);
			let bytes = more.checked_mul(size_of::<T>()).ok_or(Error::Overflow)?;
			self.budget.total_with(
				bytes
					.checked_add(size_of_val(table.as_slice()))
					.ok_or(Error::Overflow)?,
			)?;
			table
				.try_reserve_exact(more)
				.map_err(|_| Error::Allocation)?;
			if table.capacity() != table.len().checked_add(more).ok_or(Error::Overflow)? {
				return Err(Error::Allocation);
			}
			self.fixed(bytes)?;
		}
		Ok(())
	}

	/// Control and target buffers, oracle frames and retained run bits.
	pub(crate) fn scratch(&mut self, bytes: usize) -> Result<()> {
		self.budget.charge(Kind::Scratch, 0, bytes)
	}
	/// IR, source and provenance bytes, and per-instruction slots.
	pub(crate) fn fixed(&mut self, bytes: usize) -> Result<()> {
		self.budget.charge(Kind::Fixed, 0, bytes)
	}
	/// Preparation admission, pure: expand each oracle body's matrix variants under
	/// every profile it is reached by, and size its frames. It fails only on budget,
	/// numerical policy, overflow or Rust allocation, and allocates nothing native.
	pub(crate) fn admit(self) -> Result<Admitted> {
		let Self {
			inputs,
			width,
			mut budget,
			mut gates,
			mut matrices,
			sources,
			channels: channel_uploads,
			reset,
			oracles,
			channel_ids,
		} = self;
		#[cfg(feature = "qsvt")]
		let dispatch_scratch = oracles.dispatch_scratch_bytes()?;
		let oracles =
			oracles.admit(width, &mut budget, &mut gates, |matrix, profile, budget| {
				matrices.request(Source::Standalone(matrix), profile, width, &inputs, budget)
			})?;
		let static_gates = gates.occurrences;
		let private_decompositions = budget.estimate.kind(Kind::GateDecomposition).count;
		let shared_decompositions = gates.shared_decompositions(private_decompositions)?;
		drop(gates);
		budget.estimate.release(Kind::GateLookup);
		let (matrices, pairs) = matrices.admit()?;
		let channels = matrix_buffer(channel_uploads.len())?;
		drop(channel_ids);
		drop(sources);
		// The indexes and requests are gone. The admitted uploads still
		// need a separate reservation until materialization completes.
		budget.estimate.release(Kind::NativeLookup);
		let upload_bytes = budget.estimate.release(Kind::NativeUpload).bytes;
		let retained_bytes = budget.estimate.total()?;
		let report = PreparationReport {
			static_gates,
			private_decompositions,
			shared_decompositions,
			matrix_variants: matrices.profiles.len(),
			matrix_pairs: pairs.len(),
			retained_bytes,
		};
		Ok(Admitted {
			upload_bytes,
			report,
			matrices,
			pairs,
			channel_uploads,
			channels,
			reset,
			oracles,
			estimate: budget.estimate,
			#[cfg(feature = "qsvt")]
			dispatch_scratch,
		})
	}
}

/// The admitted state: requests and their estimate, no native handles. The owner's
/// admitted phase holds it beside the caller's reservation.
pub struct Admitted {
	upload_bytes: usize,
	report: PreparationReport,
	matrices: MatrixPool,
	pairs: Vec<MatrixUpload>,
	channel_uploads: Vec<ChannelUpload>,
	channels: Vec<UniquePtr<quest_sys::KrausMap>>,
	reset: bool,
	oracles: OracleCache,
	estimate: Estimate,
	#[cfg(feature = "qsvt")]
	dispatch_scratch: usize,
}
impl Admitted {
	pub(crate) const fn preparation_report(&self) -> PreparationReport {
		self.report
	}
	#[cfg(any(feature = "qsvt", all(feature = "mpi", quest_native_mpi)))]
	pub(crate) fn matrix_pair_ids(&self) -> impl ExactSizeIterator<Item = usize> {
		self.matrices.pair_ids()
	}
	/// Reserve both charges before collective commit. The second guard may
	/// drop as soon as the admitted uploads have been consumed.
	pub(crate) fn reserve<'env>(
		&self,
		resources: &'env RuntimeResources,
	) -> Result<(Reservation<'env>, Reservation<'env>)> {
		Ok((
			resources.reserve(self.bytes()?)?,
			resources.reserve(self.upload_bytes)?,
		))
	}
	/// What the caller retains after native upload.
	pub(crate) fn bytes(&self) -> Result<usize> {
		self.estimate.total()
	}
	/// A density matrix is required exactly when a Kraus channel was requested.
	pub(crate) const fn requires_density(&self) -> bool {
		!self.channel_uploads.is_empty()
	}
	/// Transient scratch for counting the dispatch schedule of every retained profile.
	#[cfg(feature = "qsvt")]
	pub(crate) const fn dispatch_scratch_bytes(&self) -> usize {
		self.dispatch_scratch
	}
	#[cfg(test)]
	const fn estimate(&self) -> &Estimate {
		&self.estimate
	}
	/// Allocate native handles, in id order, and nothing else. A collective caller runs
	/// this after its commit point. Locals release every handle on a failure.
	pub(crate) fn materialize(self) -> Result<Pools> {
		let mut matrices = self.matrices;
		for pair in self.pairs {
			matrices.pairs.push(pair.materialize()?);
		}
		let mut channels = self.channels;
		for channel in self.channel_uploads {
			channels.push(channel.materialize()?);
		}
		let reset = if self.reset {
			Some(execution::reset_channel()?)
		} else {
			None
		};
		let pools = Pools {
			matrices,
			channels,
			reset,
			oracles: self.oracles,
		};
		if ![
			(Kind::MatrixVariant, pools.matrix_variants()),
			(Kind::KrausChannel, pools.channels.len()),
			(Kind::ResetMap, usize::from(pools.reset.is_some())),
		]
		.into_iter()
		.all(|(kind, count)| self.estimate.kind(kind).count == count)
		{
			return Err(Error::Value(
				"materialization must follow the admitted requests",
			));
		}
		Ok(pools)
	}
}

/// Materialized native handles, addressed by the ids the walk stored.
pub struct Pools {
	matrices: MatrixPool,
	channels: Vec<UniquePtr<quest_sys::KrausMap>>,
	reset: Option<UniquePtr<quest_sys::KrausMap>>,
	oracles: OracleCache,
}
impl Pools {
	pub(crate) fn matrix(&self, id: MatrixId) -> Result<MatrixDispatch<'_>> {
		self.matrices.get(id)
	}
	pub(crate) fn channel(&self, id: ChannelId) -> Result<&quest_sys::KrausMap> {
		self.channels
			.get(id.0)
			.and_then(UniquePtr::as_ref)
			.ok_or(Error::Value("unmaterialized Kraus channel"))
	}
	pub(crate) fn reset(&self, _: ResetId) -> Result<&quest_sys::KrausMap> {
		self.reset
			.as_ref()
			.and_then(UniquePtr::as_ref)
			.ok_or(Error::Value("unmaterialized reset map"))
	}
	/// Dispatch a shared oracle body through its reusable frames.
	pub(crate) fn run_oracle<K: RegisterKind>(
		&mut self,
		body: OracleId,
		targets: &[usize],
		controls: &[QuantumControl],
		adjoint: bool,
		register: &mut Register<'_, K>,
	) -> Result<()> {
		self.oracles
			.run(body, targets, controls, adjoint, register, &self.matrices)
	}
	/// Ordered signed descriptors shared by direct uses and oracle bodies.
	pub(crate) const fn matrix_variants(&self) -> usize {
		self.matrices.profiles.len()
	}
	/// Distinct physical pairs in first-request order.
	pub(crate) const fn matrix_pairs(&self) -> usize {
		self.matrices.pairs.len()
	}
	/// Distinct shared oracle bodies.
	pub(crate) const fn oracle_bodies(&self) -> usize {
		self.oracles.body_count()
	}
	/// Distinct matrix variants that oracle bodies use.
	pub(crate) const fn oracle_matrix_variants(&self) -> usize {
		self.oracles.matrix_count()
	}
}

#[cfg(test)]
pub mod tests;
