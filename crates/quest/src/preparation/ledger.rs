//! The ledger: requests in, typed ids out; pure admission; materialization that only
//! allocates native handles (ADR-0014).
use super::oracle::{OracleBodies, OracleCache};
use crate::{
	Error, Register, RegisterKind, Result,
	environment::RuntimeResources,
	error::BackendResult,
	execution::{self, MatrixDispatch, MatrixUpload, NativeMatrix},
	values::{bytes_for, reserve_vec},
};
use cxx::UniquePtr;
#[cfg(any(test, feature = "qsvt", all(feature = "mpi", quest_native_mpi)))]
use quest_compile::OracleFragment;
use quest_compile::{
	Executable, GateAction, NumericalOperator, Program,
	dispatch_recipe::{
		GateDecomposition, GateRecipeKey, GateRecipeLibrary, MatrixKey, MatrixRecipe,
	},
	language::vm::QuantumControl,
};
use std::{collections::BTreeMap, sync::Arc};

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
	#[cfg(feature = "qsvt")]
	pub(crate) const fn remaining_in(&self, resources: &RuntimeResources) -> Self {
		Self {
			available: available_bytes(resources),
			..*self
		}
	}
	/// The fingerprint as a common input, so collective ranks admit one snapshot.
	#[cfg(any(feature = "qsvt", all(feature = "mpi", quest_native_mpi)))]
	pub(crate) fn fingerprint_bytes(&self) -> Vec<u8> {
		let fingerprint = &self.fingerprint;
		let mut bytes = Vec::with_capacity(28);
		bytes.extend_from_slice(&fingerprint.rounding_mode.to_le_bytes());
		bytes.extend_from_slice(&fingerprint.simd_control.to_le_bytes());
		bytes.extend_from_slice(&fingerprint.validation_epsilon.to_bits().to_le_bytes());
		bytes.extend(
			[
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
/// For concurrent owners, add their retained bytes and the
/// [library storage](quest_compile::dispatch_recipe::GateRecipeLibrary::retained_bytes)
/// once per library. If a library drops first, count
/// [the allocation](quest_compile::dispatch_recipe::GateDecomposition::ALLOCATION_BYTES)
/// once per distinct shared decomposition until its final user drops.
/// Replaying an owner does not change its report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PreparationReport {
	/// Direct static lanes and gates in each canonical oracle body once,
	/// independent of call count, control profile and direction. Runtime
	/// operands are excluded. Both retained directions of an oracle gate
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

/// The closed set of resource kinds. Pools are typed, so dispatch never downcasts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
	/// One private allocation per distinct action.
	GateDecomposition,
	/// The gate index lives only through preparation admission.
	GateLookup,
	/// Count signed descriptors. Charge their native pairs on first use only.
	MatrixVariant,
	/// A native Kraus map, deduplicated by the channel's identity.
	KrausChannel,
	/// The owner's one native reset map.
	ResetMap,
	/// Shared oracle bodies with every control profile they are reached under.
	OracleBodies,
	/// Control and target buffers, oracle frames and retained run bits.
	Scratch,
	/// IR, source and provenance bytes, and per-instruction slots.
	Fixed,
}
/// What one kind was charged: its deduplicated count and its bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Entry {
	pub(crate) count: usize,
	pub(crate) bytes: usize,
}
/// Every charge so far, by kind.
#[derive(Clone, Debug, Default)]
pub struct Estimate {
	kinds: BTreeMap<Kind, Entry>,
}
impl Estimate {
	pub(crate) fn kind(&self, kind: Kind) -> Entry {
		self.kinds.get(&kind).copied().unwrap_or_default()
	}
	pub(crate) fn total(&self) -> Result<usize> {
		self.kinds
			.values()
			.try_fold(0_usize, |sum, entry| sum.checked_add(entry.bytes))
			.ok_or(Error::Overflow)
	}
}
/// The running charge against one snapshot's available bytes.
#[derive(Debug)]
pub struct Budget {
	available: usize,
	estimate: Estimate,
}
impl Budget {
	pub(crate) fn new(available: usize) -> Self {
		Self {
			available,
			estimate: Estimate::default(),
		}
	}
	/// Charge before allocating. A charge past `available` is preparation's budget error.
	pub(crate) fn charge(&mut self, kind: Kind, count: usize, bytes: usize) -> Result<()> {
		let total = self.total_with(bytes)?;
		let entry = self.estimate.kinds.entry(kind).or_default();
		*entry = Entry {
			count: entry.count.checked_add(count).ok_or(Error::Overflow)?,
			bytes: entry.bytes.checked_add(bytes).ok_or(Error::Overflow)?,
		};
		debug_assert_eq!(self.estimate.total().ok(), Some(total));
		Ok(())
	}
	/// Check that `bytes` more would fit, without charging them: temporary storage.
	pub(crate) fn total_with(&self, bytes: usize) -> Result<usize> {
		let total = self
			.estimate
			.total()?
			.checked_add(bytes)
			.ok_or(Error::Overflow)?;
		if total > self.available {
			return Err(Error::Budget {
				requested: total,
				available: self.available,
			});
		}
		Ok(total)
	}
	pub(crate) fn remaining(&self) -> Result<usize> {
		Ok(self.available.saturating_sub(self.estimate.total()?))
	}
}

/// One signed descriptor, independent of the physical pair it selects.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct MatrixId(usize);
impl MatrixId {
	pub(super) const fn index(self) -> usize {
		self.0
	}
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

/// A signed descriptor selects a pair by first occurrence. Embedded pairs
/// already contain their signs, so only native controls need dispatch states.
struct MatrixProfile {
	pair: usize,
	states: Vec<i32>,
}

/// The retained operators keep the addresses in both lookup tables live.
/// Only the insertion-ordered vectors reach materialization.
#[derive(Default)]
pub struct MatrixVariants {
	profiles: Vec<MatrixProfile>,
	pairs: Vec<(NumericalOperator, Vec<bool>)>,
	ids: BTreeMap<MatrixKey, MatrixId>,
	pair_ids: BTreeMap<MatrixKey, usize>,
}
impl MatrixVariants {
	/// Unitary evidence and recipe sizing are checked even for a repeat: an invalid
	/// request never shortcuts admission.
	pub(super) fn request(
		&mut self,
		matrix: &NumericalOperator,
		profile: &[bool],
		width: usize,
		inputs: &PreparationInputs,
		budget: &mut Budget,
	) -> Result<MatrixId> {
		execution::admit_native_unitary(matrix, inputs.fingerprint.validation_epsilon)?;
		let recipe = MatrixRecipe::new(matrix, profile)?;
		if usize::try_from(recipe.width()).map_err(|_| Error::Overflow)? > width {
			return Err(Error::Value("matrix and controls exceed register width"));
		}
		let pair_bytes = matrix_bytes(matrix, recipe, inputs.gpu)?;
		let key = recipe.profile_key();
		if let Some(&id) = self.ids.get(&key) {
			return Ok(id);
		}
		let pair_key = recipe.pair_key();
		let existing = self.pair_ids.get(&pair_key).copied();
		// Two lookup trees, including their first nodes, and the simultaneous
		// request and dispatch storage. Check the whole delta before allocation.
		let states_len = if recipe.uses_native_controls() {
			profile.len()
		} else {
			0
		};
		let bytes = states_len
			.checked_mul(size_of::<i32>())
			.and_then(|n| {
				n.checked_add(const { size_of::<MatrixProfile>() + size_of::<MatrixKey>() + 256 })
			})
			.and_then(|n| n.checked_add(if self.ids.is_empty() { 2048 } else { 0 }))
			.and_then(|n| n.checked_add(if existing.is_none() { pair_bytes } else { 0 }))
			.ok_or(Error::Overflow)?;
		budget.total_with(bytes)?;
		let mut states = reserve_vec(states_len)?;
		if recipe.uses_native_controls() {
			states.extend(profile.iter().copied().map(i32::from));
		}
		self.profiles
			.try_reserve_exact(1)
			.map_err(|_| Error::Allocation)?;
		let mut embedding = Vec::new();
		if existing.is_none() {
			self.pairs
				.try_reserve_exact(1)
				.map_err(|_| Error::Allocation)?;
			if !recipe.uses_native_controls() {
				embedding = reserve_vec(profile.len())?;
				embedding.extend_from_slice(profile);
			}
		}
		budget.charge(Kind::MatrixVariant, 1, bytes)?;
		let pair = existing.unwrap_or_else(|| {
			let index = self.pairs.len();
			self.pairs.push((matrix.clone(), embedding));
			self.pair_ids.insert(pair_key, index);
			index
		});
		let id = MatrixId(self.profiles.len());
		self.profiles.push(MatrixProfile { pair, states });
		self.ids.insert(key, id);
		Ok(id)
	}
}
/// Native forward and adjoint storage, staging and key allowance for one pair.
fn matrix_bytes(matrix: &NumericalOperator, recipe: MatrixRecipe<'_>, gpu: bool) -> Result<usize> {
	let entries = crate::native_admission::matrix_elements(
		if recipe.is_diagonal() {
			crate::native_admission::MatrixKind::DiagMatr
		} else {
			crate::native_admission::MatrixKind::CompMatr
		},
		usize::try_from(recipe.native_dimension().ilog2()).map_err(|_| Error::Overflow)?,
	)?;
	let embedding = if recipe.uses_native_controls() {
		0
	} else {
		recipe.signed_profile().len()
	};
	bytes_for(entries, if gpu { 16 } else { 12 })?
		.checked_add(matrix.bytes())
		.and_then(|n| n.checked_add(embedding))
		.and_then(|n| {
			n.checked_add(
				const {
					size_of::<MatrixKey>()
						+ size_of::<(NumericalOperator, Vec<bool>)>()
						+ size_of::<NativeMatrix>()
						+ size_of::<MatrixUpload>()
						+ 256
				},
			)
		})
		.ok_or(Error::Overflow)
}
/// Native operators and superoperator, with their staging.
fn kraus_bytes(kraus: &[NumericalOperator], gpu: bool) -> Result<usize> {
	let dimension = kraus
		.first()
		.ok_or(Error::Value("empty Kraus channel"))?
		.dimension()
		.max(2);
	let square = dimension.checked_mul(dimension).ok_or(Error::Overflow)?;
	let count = square
		.checked_mul(square)
		.and_then(|n| n.checked_mul(if gpu { 8 } else { 4 }))
		.and_then(|n| {
			square
				.checked_mul(kraus.len())
				.and_then(|m| m.checked_mul(6))
				.and_then(|m| n.checked_add(m))
		})
		.ok_or(Error::Overflow)?;
	bytes_for(count, 1)
}
/// The reset map is one two-operator, one-qubit Kraus map.
const RESET_BYTES: usize = 4096;

/// The index is only needed during the walk. The prepared operands keep
/// their own references to the immutable decompositions.
#[derive(Default)]
pub(super) struct GateRequests<'library> {
	library: Option<&'library mut GateRecipeLibrary>,
	index: BTreeMap<GateRecipeKey, GateDecomposition>,
	occurrences: usize,
}

impl GateRequests<'_> {
	pub(super) fn request(
		&mut self,
		action: &GateAction,
		budget: &mut Budget,
	) -> Result<GateDecomposition> {
		let occurrences = self.occurrences.checked_add(1).ok_or(Error::Overflow)?;
		let handle = self.decomposition(action, budget)?;
		self.occurrences = occurrences;
		Ok(handle)
	}
	/// The second direction of a retained gate does not add an occurrence.
	pub(super) fn decomposition(
		&mut self,
		action: &GateAction,
		budget: &mut Budget,
	) -> Result<GateDecomposition> {
		let key = GateRecipeKey::new(action)?;
		if let Some(handle) = self.index.get(&key) {
			return Ok(handle.clone());
		}
		// Model a full root node up front. Allow four key/handle slots
		// per additional key for partially filled nodes, links and splits.
		let lookup = if self.index.is_empty() {
			1024
		} else {
			const { 4 * size_of::<(GateRecipeKey, GateDecomposition)>() }
		};
		budget.total_with(lookup)?;
		let shared = match &mut self.library {
			Some(library) => library.get_or_insert(key)?,
			None => None,
		};
		let handle = if let Some(handle) = shared {
			handle
		} else {
			budget.total_with(
				GateDecomposition::ALLOCATION_BYTES
					.checked_add(lookup)
					.ok_or(Error::Overflow)?,
			)?;
			budget.charge(
				Kind::GateDecomposition,
				1,
				GateDecomposition::ALLOCATION_BYTES,
			)?;
			key.decompose()?
		};
		budget.charge(Kind::GateLookup, 1, lookup)?;
		self.index.insert(key, handle.clone());
		Ok(handle)
	}
}

/// Requests in, ids out. Every request is charged against the snapshot's available
/// bytes as it is made, so the walk's own Rust allocations never outrun the budget.
pub struct Requests<'library> {
	inputs: PreparationInputs,
	width: usize,
	budget: Budget,
	gates: GateRequests<'library>,
	matrices: MatrixVariants,
	channels: Vec<Arc<[NumericalOperator]>>,
	channel_ids: BTreeMap<usize, ChannelId>,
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
	/// A native matrix variant for this control profile. Unitary evidence must meet the
	/// snapshot's validation epsilon.
	pub(crate) fn matrix(
		&mut self,
		matrix: &NumericalOperator,
		profile: &[bool],
	) -> Result<MatrixId> {
		self.matrices
			.request(matrix, profile, self.width, &self.inputs, &mut self.budget)
	}
	/// A native Kraus map, shared by every request of the same channel.
	pub(crate) fn channel(&mut self, kraus: &Arc<[NumericalOperator]>) -> Result<ChannelId> {
		let bytes = kraus_bytes(kraus, self.inputs.gpu)?;
		let key = kraus.as_ptr().addr();
		if let Some(&id) = self.channel_ids.get(&key) {
			return Ok(id);
		}
		self.budget.charge(Kind::KrausChannel, 1, bytes)?;
		self.channels
			.try_reserve(1)
			.map_err(|_| Error::Allocation)?;
		let id = ChannelId(self.channels.len());
		self.channels.push(Arc::clone(kraus));
		self.channel_ids.insert(key, id);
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
	#[cfg(any(test, feature = "qsvt", all(feature = "mpi", quest_native_mpi)))]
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
		plan: &Program<Executable>,
	) -> Result<BTreeMap<usize, (OracleId, bool)>> {
		self.oracles.structured(plan, &mut self.budget)?;
		let mut ids = BTreeMap::new();
		for (&capture, fragment) in plan.oracle_captures() {
			if let Some(body) = self.oracles.index(fragment) {
				ids.insert(capture, (body, fragment.is_adjoint()));
			}
		}
		Ok(ids)
	}
	/// Every byte charged so far.
	#[cfg(test)]
	pub(crate) fn charged(&self) -> Result<usize> {
		self.budget.estimate.total()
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
			channels,
			reset,
			oracles,
			..
		} = self;
		#[cfg(feature = "qsvt")]
		let dispatch_scratch = oracles.dispatch_scratch_bytes()?;
		let oracles =
			oracles.admit(width, &mut budget, &mut gates, |matrix, profile, budget| {
				matrices.request(matrix, profile, width, &inputs, budget)
			})?;
		let static_gates = gates.occurrences;
		let private_decompositions = budget.estimate.kind(Kind::GateDecomposition).count;
		let shared_decompositions = gates
			.index
			.len()
			.checked_sub(private_decompositions)
			.ok_or(Error::Overflow)?;
		drop(gates);
		budget.estimate.kinds.remove(&Kind::GateLookup);
		let report = PreparationReport {
			static_gates,
			private_decompositions,
			shared_decompositions,
			matrix_variants: matrices.profiles.len(),
			matrix_pairs: matrices.pairs.len(),
			retained_bytes: budget.estimate.total()?,
		};
		let mut pairs = reserve_vec(matrices.pairs.len())?;
		for (matrix, embedding) in &matrices.pairs {
			pairs.push(MatrixUpload::new(MatrixRecipe::new(matrix, embedding)?)?);
		}
		Ok(Admitted {
			report,
			matrices: MatrixPool {
				profiles: matrices.profiles,
				pairs: reserve_vec(matrices.pairs.len())?,
			},
			pairs,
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
	report: PreparationReport,
	matrices: MatrixPool,
	pairs: Vec<MatrixUpload>,
	channels: Vec<Arc<[NumericalOperator]>>,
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
		self.matrices.profiles.iter().map(|profile| profile.pair)
	}
	/// What the caller reserves.
	pub(crate) fn bytes(&self) -> Result<usize> {
		self.estimate.total()
	}
	/// A density matrix is required exactly when a Kraus channel was requested.
	pub(crate) const fn requires_density(&self) -> bool {
		!self.channels.is_empty()
	}
	/// Transient scratch for counting the dispatch schedule of every retained profile.
	#[cfg(feature = "qsvt")]
	pub(crate) const fn dispatch_scratch_bytes(&self) -> usize {
		self.dispatch_scratch
	}
	#[cfg(test)]
	pub(crate) const fn estimate(&self) -> &Estimate {
		&self.estimate
	}
	/// Allocate native handles, in id order, and nothing else. A collective caller runs
	/// this after its commit point. Locals release every handle on a failure.
	pub(crate) fn materialize(self) -> Result<Pools> {
		let mut matrices = self.matrices;
		for pair in self.pairs {
			matrices.pairs.push(pair.materialize()?);
		}
		let mut channels = reserve_vec(self.channels.len())?;
		for kraus in &self.channels {
			channels.push(execution::prepare_kraus(kraus)?);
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
		debug_assert!(
			[
				(Kind::MatrixVariant, pools.matrix_variants()),
				(Kind::KrausChannel, pools.channels.len()),
				(Kind::ResetMap, usize::from(pools.reset.is_some())),
			]
			.into_iter()
			.all(|(kind, count)| self.estimate.kind(kind).count == count),
			"materialization must follow the admitted requests"
		);
		Ok(pools)
	}
}

pub(super) struct MatrixPool {
	profiles: Vec<MatrixProfile>,
	pairs: Vec<NativeMatrix>,
}
impl MatrixPool {
	pub(super) fn get(&self, id: MatrixId) -> Result<MatrixDispatch<'_>> {
		let profile = self
			.profiles
			.get(id.index())
			.ok_or(Error::Value("unmaterialized matrix profile"))?;
		Ok(MatrixDispatch {
			pair: self
				.pairs
				.get(profile.pair)
				.ok_or(Error::Value("unmaterialized matrix pair"))?,
			states: &profile.states,
		})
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
pub mod tests {
	use super::*;
	use crate::preparation::stamp::tests::fingerprint;
	use crate::{Complex64, Environment, QubitCount};
	use googletest::prelude::*;
	use proptest::test_runner::TestCaseError;
	use quest_compile::{Control, ControlState, Gate, MatrixPolicy, QuantumRegionBuilder};
	use std::collections::BTreeSet;

	pub const fn inputs(available: usize) -> PreparationInputs {
		PreparationInputs {
			fingerprint: fingerprint(1e-12),
			available,
			gpu: false,
		}
	}
	fn operator(
		rows: usize,
		value: impl Fn(usize, usize) -> f64,
	) -> crate::Result<NumericalOperator> {
		let matrix = faer::Mat::from_fn(rows, rows, |row, col| {
			crate::Complex64::new(value(row, col), 0.0)
		});
		Ok(NumericalOperator::from_view(
			matrix.as_ref(),
			MatrixPolicy::default(),
		)?)
	}
	fn swap() -> crate::Result<NumericalOperator> {
		operator(2, |row, col| f64::from(row != col))
	}

	// ---- pure admission: no environment

	#[gtest]
	fn an_inadmissible_numerical_policy_is_rejected_before_any_request() {
		let mut flushing = inputs(usize::MAX);
		flushing.fingerprint.flush_to_zero = true;
		expect_true!(matches!(
			Requests::new(&flushing, 2),
			Err(Error::Unsupported(_))
		));
	}

	#[gtest]
	fn unitary_evidence_past_the_snapshot_epsilon_is_rejected() -> googletest::Result<()> {
		// Rows of norm sqrt(1 + 1e-16): unitary within 1e-6, not within 1e-12.
		let skewed = operator(2, |row, col| match (row, col) {
			(0, 0) | (1, 1) => 1.0,
			(0, 1) => 1e-8,
			_ => 0.0,
		})?
		.admit_unitary(1e-6, MatrixPolicy::default(), 64)?;
		let mut requests = Requests::new(&inputs(usize::MAX), 2)?;
		expect_true!(matches!(
			requests.matrix(&skewed, &[]),
			Err(Error::Value(_))
		));
		let mut tolerant = inputs(usize::MAX);
		tolerant.fingerprint.validation_epsilon = 1e-6;
		expect_true!(Requests::new(&tolerant, 2)?.matrix(&skewed, &[]).is_ok());
		Ok(())
	}

	#[gtest]
	fn repeated_unitary_requests_still_validate_evidence_and_control_width()
	-> googletest::Result<()> {
		let skewed = operator(2, |row, col| if row == col { 1e-8 } else { 1.0 })?.admit_unitary(
			1e-6,
			MatrixPolicy::default(),
			64,
		)?;
		let mut tolerant = inputs(usize::MAX);
		tolerant.fingerprint.validation_epsilon = 1e-6;
		let mut requests = Requests::new(&tolerant, 2)?;
		let first = requests.matrix(&skewed, &[false])?;
		let charged = requests.budget.estimate.total()?;
		expect_true!(requests.matrix(&skewed, &[true, false]).is_err());
		let strict = inputs(usize::MAX);
		for profile in [[false], [true]] {
			expect_true!(matches!(
				requests
					.matrices
					.request(&skewed, &profile, 2, &strict, &mut requests.budget),
				Err(Error::Value(_))
			));
		}
		expect_eq!(requests.matrix(&skewed, &[false])?, first);
		expect_eq!(requests.admit()?.bytes()?, charged);
		Ok(())
	}

	#[gtest]
	fn a_request_past_the_available_budget_is_rejected_inside_the_walk() -> googletest::Result<()> {
		let mut requests = Requests::new(&inputs(1000), 6)?;
		requests.fixed(600)?;
		expect_that!(
			requests.scratch(401),
			err(pat!(Error::Budget {
				requested: eq(&1001),
				available: eq(&1000),
			}))
		);
		expect_true!(matches!(
			requests.matrix(&swap()?, &[true, false]),
			Err(Error::Budget { .. })
		));
		expect_eq!(requests.admit()?.bytes()?, 600);
		Ok(())
	}

	#[gtest]
	fn byte_count_overflow_is_rejected() -> googletest::Result<()> {
		let mut requests = Requests::new(&inputs(usize::MAX), 2)?;
		requests.scratch(usize::MAX)?;
		expect_that!(requests.fixed(1), err(pat!(Error::Overflow)));
		Ok(())
	}

	#[gtest]
	fn oracle_discovery_and_retained_profiles_share_one_budget() -> googletest::Result<()> {
		let body = oracle_body()?;
		let mut requests = Requests::new(&inputs(700), 2)?;
		requests.oracle(&body, &[])?;
		let charged = requests.budget.estimate.total()?;
		expect_true!(matches!(
			requests.oracle(&body, &[true]),
			Err(Error::Budget { .. })
		));
		// The rejected profile is neither retained nor charged.
		expect_eq!(requests.budget.estimate.total()?, charged);
		Ok(())
	}

	#[gtest]
	fn profile_discovery_obeys_the_preparation_budget() -> googletest::Result<()> {
		// Discovery runs under the remaining budget as its storage cap.
		let mut requests = Requests::new(&inputs(1), 1)?;
		expect_true!(requests.oracle(&oracle_body()?, &[]).is_err());
		expect_eq!(requests.admit()?.bytes()?, 0);
		Ok(())
	}

	#[gtest]
	fn a_rejected_private_gate_leaves_the_previous_hit_usable() -> googletest::Result<()> {
		let action = GateAction::GlobalPhase(0.25);
		let mut probe = Requests::new(&inputs(usize::MAX), 1)?;
		probe.gate(&action)?;
		let peak = probe.charged()?;
		let mut requests = Requests::new(&inputs(peak), 1)?;
		let first = requests.gate(&action)?;
		expect_true!(matches!(
			requests.gate(&action.adjoint()),
			Err(Error::Budget { .. })
		));
		let repeated = requests.gate(&action)?;
		expect_true!(first.shares_storage_with(&repeated));
		let report = requests.admit()?.preparation_report();
		expect_eq!(report.static_gates, 2);
		expect_eq!(report.private_decompositions, 1);
		expect_eq!(report.retained_bytes, GateDecomposition::ALLOCATION_BYTES);
		Ok(())
	}

	#[gtest]
	fn gate_hits_charge_one_private_fallback_per_exact_action() -> googletest::Result<()> {
		use quest_compile::dispatch_recipe::RecipeLimits;
		let angles = proptest::sample::select(vec![0.0, -0.0, 0.25, -0.25, 0.25_f64.next_up()]);
		check_random_walks(angles, |angles, use_library| {
			let mut library =
				GateRecipeLibrary::new(RecipeLimits::new(100, 2, 4096).map_err(fail)?);
			let mut requests = Requests::new(&inputs(usize::MAX), 1)
				.map_err(fail)?
				.with_library(use_library.then_some(&mut library));
			let mut seen = BTreeMap::new();
			for &angle in &angles {
				let handle = requests
					.gate(&GateAction::GlobalPhase(angle))
					.map_err(fail)?;
				let first = seen
					.entry(angle.to_bits())
					.or_insert_with(|| handle.clone());
				proptest::prop_assert!(handle.shares_storage_with(first));
			}
			let admitted = requests.admit().map_err(fail)?;
			let report = admitted.preparation_report();
			let shared = if use_library { seen.len().min(2) } else { 0 };
			let private = seen.len().saturating_sub(shared);
			proptest::prop_assert_eq!(report.static_gates, angles.len());
			proptest::prop_assert_eq!(library.len(), shared);
			proptest::prop_assert_eq!(report.shared_decompositions, shared);
			proptest::prop_assert_eq!(report.private_decompositions, private);
			// The ledger only holds references in the caller's operand slots.
			// The temporary lookup must be gone from the retained charge.
			proptest::prop_assert_eq!(
				admitted.bytes().map_err(fail)?,
				private.saturating_mul(GateDecomposition::ALLOCATION_BYTES)
			);
			Ok(())
		})
	}

	// ---- the matrix-variant kind

	#[gtest]
	fn a_variant_is_one_matrix_under_one_exact_signed_profile() -> googletest::Result<()> {
		let matrix = swap()?;
		let mut requests = Requests::new(&inputs(usize::MAX), 3)?;
		let first = requests.matrix(&matrix, &[false, true])?;
		let charged = requests.budget.estimate.kind(Kind::MatrixVariant);
		let dimension = MatrixRecipe::new(&matrix, &[false, true])?.dimension();
		let square = dimension.checked_mul(dimension).ok_or(Error::Overflow)?;
		expect_true!(charged.bytes >= bytes_for(square, 12)?);
		// A clone shares the storage: the same variant, charged once.
		expect_eq!(requests.matrix(&matrix.clone(), &[false, true])?, first);
		expect_eq!(requests.budget.estimate.kind(Kind::MatrixVariant), charged);
		// Another profile, or equal values in other storage, is another variant.
		expect_ne!(requests.matrix(&matrix, &[true, false])?, first);
		expect_ne!(requests.matrix(&swap()?, &[false, true])?, first);
		expect_eq!(requests.budget.estimate.kind(Kind::MatrixVariant).count, 3);
		let mut gpu = inputs(usize::MAX);
		gpu.gpu = true;
		let mut on_gpu = Requests::new(&gpu, 3)?;
		on_gpu.matrix(&matrix, &[false, true])?;
		expect_gt!(
			on_gpu.budget.estimate.kind(Kind::MatrixVariant).bytes,
			charged.bytes
		);
		Ok(())
	}

	#[gtest]
	fn a_scalar_embeds_natively_and_an_oversized_profile_publishes_nothing()
	-> googletest::Result<()> {
		let scalar = operator(1, |_, _| 1.0)?;
		let mut requests = Requests::new(&inputs(usize::MAX), 2)?;
		requests.matrix(&scalar, &[])?;
		expect_true!(requests.budget.estimate.kind(Kind::MatrixVariant).bytes >= bytes_for(2, 12)?);
		let before = requests.budget.estimate.kind(Kind::MatrixVariant);
		let controls = vec![false; usize::try_from(usize::BITS)?];
		expect_true!(requests.matrix(&scalar, &controls).is_err());
		expect_eq!(requests.budget.estimate.kind(Kind::MatrixVariant), before);
		Ok(())
	}

	#[gtest]
	fn unitary_evidence_is_its_own_cheaper_variant() -> googletest::Result<()> {
		let general = swap()?;
		let unitary = general
			.clone()
			.admit_unitary(1e-12, MatrixPolicy::default(), 64)?;
		let profile = [false, true, true];
		let mut requests = Requests::new(&inputs(usize::MAX), 4)?;
		let general_id = requests.matrix(&general, &profile)?;
		let general_bytes = requests.budget.estimate.kind(Kind::MatrixVariant).bytes;
		let unitary_id = requests.matrix(&unitary, &profile)?;
		let unitary_bytes = requests
			.budget
			.estimate
			.kind(Kind::MatrixVariant)
			.bytes
			.checked_sub(general_bytes)
			.ok_or(Error::Overflow)?;
		expect_ne!(unitary_id, general_id);
		expect_gt!(unitary_bytes, 0);
		expect_lt!(unitary_bytes.saturating_mul(2), general_bytes);
		expect_eq!(requests.matrix(&unitary.clone(), &profile)?, unitary_id);
		Ok(())
	}

	#[gtest]
	fn a_compacted_owned_matrix_fits_the_same_budget_as_a_copied_view() -> googletest::Result<()> {
		let mut source = faer::Mat::from_fn(2, 2, |r, c| Complex64::new(f64::from(r != c), 0.0));
		source
			.try_reserve(65_536, 4)
			.map_err(|_| Error::Allocation)?;
		let compact = NumericalOperator::from_view(&source, MatrixPolicy::default())?;
		let owned = NumericalOperator::from_owned(source)?;

		let mut reference = Requests::new(&inputs(1 << 20), 2)?;
		reference.matrix(&compact, &[false])?;
		let bytes = reference.admit()?.bytes()?;
		let mut short = Requests::new(&inputs(bytes.saturating_sub(1)), 2)?;
		expect_true!(matches!(
			short.matrix(&owned, &[false]),
			Err(Error::Budget { .. })
		));
		expect_eq!(short.admit()?.bytes()?, 0);
		let mut exact = Requests::new(&inputs(bytes), 2)?;
		exact.matrix(&owned, &[false])?;
		expect_eq!(exact.admit()?.bytes()?, bytes);
		Ok(())
	}

	#[gtest]
	fn native_controls_charge_each_profile_but_only_one_pair_per_storage_and_evidence()
	-> googletest::Result<()> {
		let matrix = swap()?;
		let admit = |matrix: NumericalOperator, tolerance| {
			matrix.admit_unitary(tolerance, MatrixPolicy::default(), 64)
		};
		let unitary = admit(matrix.clone(), 1e-12)?;
		let new_evidence = admit(matrix, 1e-10)?;
		let other_storage = admit(swap()?, 1e-12)?;
		let mut one = Requests::new(&inputs(usize::MAX), 3)?;
		one.matrix(&unitary, &[false, true])?;
		let bytes = one.admit()?.bytes()?;
		let mut two = Requests::new(&inputs(usize::MAX), 3)?;
		two.matrix(&unitary, &[false, true])?;
		two.matrix(&unitary, &[true, false])?;
		let shared = two.admit()?.bytes()?;
		expect_gt!(shared, bytes);
		expect_lt!(shared, bytes.saturating_mul(2));

		let mut limited = Requests::new(&inputs(shared), 3)?;
		let first = limited.matrix(&unitary, &[false, true])?;
		for different in [&new_evidence, &other_storage] {
			expect_true!(matches!(
				limited.matrix(different, &[true, false]),
				Err(Error::Budget { .. })
			));
		}
		let second = limited.matrix(&unitary, &[true, false])?;
		expect_ne!(first, second);
		expect_eq!(first, limited.matrix(&unitary.clone(), &[false, true])?);
		expect_true!(limited.matrix(&unitary, &[]).is_err());
		expect_eq!(limited.admit()?.bytes()?, shared);
		Ok(())
	}

	#[gtest]
	fn a_cloned_matrix_on_other_targets_is_one_variant() -> googletest::Result<()> {
		// Targets are not part of the key: instructions on any wires share the variant.
		let matrix = swap()?;
		let mut requests = Requests::new(&inputs(usize::MAX), 6)?;
		let ids = [
			requests.matrix(&matrix, &[])?,
			requests.matrix(&matrix.clone(), &[])?,
			requests.matrix(&matrix, &[true])?,
			requests.matrix(&matrix.clone(), &[true])?,
		];
		expect_eq!(ids[0], ids[1]);
		expect_eq!(ids[2], ids[3]);
		expect_ne!(ids[0], ids[2]);
		expect_eq!(requests.budget.estimate.kind(Kind::MatrixVariant).count, 2);
		Ok(())
	}

	#[gtest]
	fn a_channel_is_one_map_and_the_reset_map_is_one_per_owner() -> googletest::Result<()> {
		let kraus: Arc<[NumericalOperator]> = Arc::from(vec![swap()?]);
		let mut requests = Requests::new(&inputs(usize::MAX), 2)?;
		let first = requests.channel(&kraus)?;
		expect_eq!(requests.channel(&Arc::clone(&kraus))?, first);
		let other: Arc<[NumericalOperator]> = Arc::from(vec![swap()?]);
		expect_ne!(requests.channel(&other)?, first);
		requests.reset()?;
		requests.reset()?;
		let admitted = requests.admit()?;
		expect_true!(admitted.requires_density());
		expect_eq!(admitted.estimate().kind(Kind::KrausChannel).count, 2);
		expect_eq!(admitted.estimate().kind(Kind::ResetMap).count, 1);
		Ok(())
	}

	// ---- the property: estimate against materialization

	/// A one-qubit oracle body with a gate and a numerical operation.
	fn oracle_body() -> crate::Result<OracleFragment> {
		let mut builder = QuantumRegionBuilder::new(1, 0)?;
		builder.gate(Gate::X, &[builder.qubit(0)?], &[])?;
		Ok(OracleFragment::builder(builder.finish()?.bind(&[])?)
			.matrix_tolerance(1e-12)?
			.build()?)
	}
	fn numerical_body(matrix: &NumericalOperator) -> crate::Result<OracleFragment> {
		let mut builder = QuantumRegionBuilder::new(2, 0)?;
		let (a, b) = (builder.qubit(0)?, builder.qubit(1)?);
		builder.gate(Gate::H, &[a], &[])?;
		builder.numerical(matrix.clone(), &[a], &[Control::new(b, ControlState::Zero)])?;
		Ok(OracleFragment::builder(builder.finish()?.bind(&[])?)
			.matrix_tolerance(1e-12)?
			.build()?)
	}
	/// Calls the numerical body under a further control: nested profiles.
	fn nested_body(inner: &OracleFragment) -> crate::Result<OracleFragment> {
		let mut builder = QuantumRegionBuilder::new(3, 0)?;
		let qubits = [builder.qubit(0)?, builder.qubit(1)?];
		builder.oracle(
			inner,
			&qubits,
			&[Control::new(builder.qubit(2)?, ControlState::One)],
		)?;
		Ok(OracleFragment::builder(builder.finish()?.bind(&[])?)
			.matrix_tolerance(1e-12)?
			.build()?)
	}

	pub struct Fixtures {
		matrices: Vec<NumericalOperator>,
		channels: Vec<Arc<[NumericalOperator]>>,
		oracles: Vec<OracleFragment>,
	}
	impl Fixtures {
		pub(crate) fn matrix(&self, index: usize) -> &NumericalOperator {
			&self.matrices[index]
		}
		pub(crate) fn channel(&self, index: usize) -> &Arc<[NumericalOperator]> {
			&self.channels[index]
		}
		pub(crate) fn channel_width(&self, index: usize) -> usize {
			self.channels[index][0].num_qubits()
		}
		pub(crate) fn oracle(&self, index: usize) -> &OracleFragment {
			&self.oracles[index]
		}
	}
	/// No two matrices agree in both width and first element, and no first element is 1:
	/// applying a handle to a basis state tells which matrix and profile it was built for.
	pub fn fixtures() -> crate::Result<Fixtures> {
		let hadamard = operator(2, |row, col| {
			if row == 1 && col == 1 {
				-std::f64::consts::FRAC_1_SQRT_2
			} else {
				std::f64::consts::FRAC_1_SQRT_2
			}
		})?;
		let diagonal = operator(2, |row, col| match (row, col) {
			(0, 0) => -1.0,
			(1, 1) => 1.0,
			_ => 0.0,
		})?;
		let dense = operator(4, |row, col| f64::from(row == col ^ 3))?;
		let unitary = swap()?.admit_unitary(1e-12, MatrixPolicy::default(), 64)?;
		let half = std::f64::consts::FRAC_1_SQRT_2;
		let dephasing: Arc<[NumericalOperator]> = Arc::from(vec![
			operator(2, |row, col| if row == col { half } else { 0.0 })?,
			operator(2, |row, col| match (row, col) {
				(0, 0) => half,
				(1, 1) => -half,
				_ => 0.0,
			})?,
		]);
		let swap_channel: Arc<[NumericalOperator]> =
			Arc::from(vec![operator(4, |row, col| f64::from(row == col ^ 3))?]);
		let numerical = numerical_body(&hadamard)?;
		let nested = nested_body(&numerical)?;
		Ok(Fixtures {
			matrices: vec![hadamard, diagonal, dense, unitary],
			channels: vec![dephasing, swap_channel],
			oracles: vec![oracle_body()?, numerical, nested],
		})
	}

	#[derive(Clone, Debug)]
	pub enum Request {
		Matrix(usize, Vec<bool>),
		Channel(usize),
		Reset,
		Oracle(usize, Vec<bool>),
		Scratch(usize),
		Fixed(usize),
	}
	pub fn request() -> impl proptest::strategy::Strategy<Value = Request> {
		use proptest::prelude::*;
		let profile = || proptest::collection::vec(any::<bool>(), 0..=2);
		prop_oneof![
			(0..4_usize, profile()).prop_map(|(index, profile)| Request::Matrix(index, profile)),
			(0..2_usize).prop_map(Request::Channel),
			Just(Request::Reset),
			(0..3_usize, profile()).prop_map(|(index, profile)| Request::Oracle(index, profile)),
			(0..4096_usize).prop_map(Request::Scratch),
			(0..4096_usize).prop_map(Request::Fixed),
		]
	}

	/// `QuEST` 4.3's storage for one dense matrix: flat elements, row pointers, flags,
	/// and on a GPU a device copy of the elements.
	#[expect(
		clippy::arithmetic_side_effects,
		reason = "Layouts of the fixtures' one- and two-qubit handles cannot overflow"
	)]
	const fn comp_matr(qubits: usize, gpu: bool) -> usize {
		let rows = 1 << qubits;
		let elements = rows * rows * 16;
		elements + rows * 8 + 64 + if gpu { elements } else { 0 }
	}
	#[expect(
		clippy::arithmetic_side_effects,
		reason = "Layouts of the fixtures' one- and two-qubit handles cannot overflow"
	)]
	const fn diag_matr(qubits: usize, gpu: bool) -> usize {
		let elements = (1 << qubits) * 16;
		elements + 64 + if gpu { elements } else { 0 }
	}
	/// Operators, each with row pointers, plus the superoperator and its device copy.
	#[expect(
		clippy::arithmetic_side_effects,
		reason = "Layouts of the fixtures' one- and two-qubit handles cannot overflow"
	)]
	const fn kraus_map(qubits: usize, operators: usize, gpu: bool) -> usize {
		let rows = 1 << qubits;
		let superop = rows * rows;
		let elements = superop * superop * 16;
		operators * (rows * rows * 16 + rows * 8 + 8)
			+ elements
			+ superop * 8
			+ 64
			+ if gpu { elements } else { 0 }
	}
	#[expect(
		clippy::arithmetic_side_effects,
		reason = "Layouts of the fixtures' one- and two-qubit handles cannot overflow"
	)]
	fn layout(handle: &NativeMatrix, gpu: bool) -> usize {
		match handle {
			NativeMatrix::Dense { qubits, .. } => 2 * comp_matr(*qubits, gpu),
			NativeMatrix::UnitaryDense { target_count, .. } => 2 * comp_matr(*target_count, gpu),
			NativeMatrix::Diagonal { qubits, .. } => 2 * diag_matr(*qubits, gpu),
		}
	}
	/// What one walk of random requests got back, by the key of each request. A key seen
	/// again must return the id it returned before.
	#[derive(Default)]
	pub struct ReturnedIds {
		matrices: BTreeMap<(usize, Vec<bool>), MatrixId>,
		channels: BTreeMap<usize, ChannelId>,
		reset: Option<ResetId>,
		oracles: BTreeMap<usize, (OracleId, BTreeSet<Vec<bool>>)>,
	}
	pub fn fail(error: impl std::fmt::Display) -> TestCaseError {
		TestCaseError::fail(error.to_string())
	}
	/// The controls sit above every target, so any fixture fits below them.
	pub const WIDTH: usize = 6;
	pub const FIRST_CONTROL: usize = 4;
	impl ReturnedIds {
		pub(crate) fn matrix(
			&mut self,
			index: usize,
			profile: Vec<bool>,
			id: MatrixId,
		) -> std::result::Result<(), TestCaseError> {
			let first = *self.matrices.entry((index, profile)).or_insert(id);
			proptest::prop_assert_eq!(first, id);
			Ok(())
		}
		pub(crate) fn channel(
			&mut self,
			index: usize,
			id: ChannelId,
		) -> std::result::Result<(), TestCaseError> {
			let first = *self.channels.entry(index).or_insert(id);
			proptest::prop_assert_eq!(first, id);
			Ok(())
		}
		pub(crate) const fn reset(&mut self, id: ResetId) {
			self.reset = Some(id);
		}
		/// One body per fragment, whatever profile reaches it.
		pub(crate) fn oracle(
			&mut self,
			index: usize,
			profile: Vec<bool>,
			id: OracleId,
		) -> std::result::Result<(), TestCaseError> {
			let (first, profiles) = self
				.oracles
				.entry(index)
				.or_insert_with(|| (id, BTreeSet::new()));
			proptest::prop_assert_eq!(*first, id);
			profiles.insert(profile);
			Ok(())
		}
		/// Admit and materialize what was walked, then hold the pools to the estimate and
		/// to these ids.
		pub(crate) fn check(
			&self,
			requests: Requests<'_>,
			fixtures: &Fixtures,
			environment: &Environment,
			gpu: bool,
		) -> std::result::Result<(), TestCaseError> {
			let admitted = requests.admit().map_err(fail)?;
			proptest::prop_assert_eq!(admitted.requires_density(), !self.channels.is_empty());
			let estimate = admitted.estimate().clone();
			let mut pools = admitted.materialize().map_err(fail)?;
			self.check_deduplication(&estimate, &pools)?;
			self.check_layout(&estimate, &pools, fixtures, gpu)?;
			self.check_addresses(&mut pools, fixtures, environment)
		}
		/// Different keys have different ids, and each kind holds one handle per key.
		fn check_deduplication(
			&self,
			estimate: &Estimate,
			pools: &Pools,
		) -> std::result::Result<(), TestCaseError> {
			let distinct = self.matrices.values().collect::<BTreeSet<_>>();
			proptest::prop_assert_eq!(distinct.len(), self.matrices.len());
			let distinct = self.channels.values().collect::<BTreeSet<_>>();
			proptest::prop_assert_eq!(distinct.len(), self.channels.len());
			let distinct = self.oracles.values().map(|(id, _)| id);
			proptest::prop_assert_eq!(distinct.collect::<BTreeSet<_>>().len(), self.oracles.len());
			proptest::prop_assert_eq!(
				estimate.kind(Kind::MatrixVariant).count,
				pools.matrix_variants()
			);
			// Oracle bodies request variants of their own.
			if self.oracles.is_empty() {
				proptest::prop_assert_eq!(pools.matrix_variants(), self.matrices.len());
				// Only fixture 3 has individual unitary evidence.
				let native = self
					.matrices
					.keys()
					.filter(|(index, _)| *index == 3)
					.count();
				let embedded = self
					.matrices
					.keys()
					.filter(|(index, _)| *index != 3)
					.count();
				proptest::prop_assert_eq!(
					pools.matrix_pairs(),
					embedded.saturating_add(usize::from(native > 0))
				);
			}
			proptest::prop_assert_eq!(estimate.kind(Kind::KrausChannel).count, self.channels.len());
			proptest::prop_assert_eq!(pools.channels.len(), self.channels.len());
			let resets = usize::from(self.reset.is_some());
			proptest::prop_assert_eq!(estimate.kind(Kind::ResetMap).count, resets);
			proptest::prop_assert_eq!(usize::from(pools.reset.is_some()), resets);
			Ok(())
		}
		/// Per kind, the estimate is at least the materialized handles' layout.
		fn check_layout(
			&self,
			estimate: &Estimate,
			pools: &Pools,
			fixtures: &Fixtures,
			gpu: bool,
		) -> std::result::Result<(), TestCaseError> {
			let matrices = pools
				.matrices
				.pairs
				.iter()
				.map(|handle| layout(handle, gpu))
				.chain(
					pools
						.matrices
						.profiles
						.iter()
						.map(|profile| size_of_val(profile.states.as_slice())),
				)
				.sum::<usize>();
			proptest::prop_assert!(estimate.kind(Kind::MatrixVariant).bytes >= matrices);
			let channels = self
				.channels
				.keys()
				.map(|&index| {
					let operators = fixtures.channel(index).len();
					kraus_map(fixtures.channel_width(index), operators, gpu)
				})
				.sum::<usize>();
			proptest::prop_assert!(estimate.kind(Kind::KrausChannel).bytes >= channels);
			if self.reset.is_some() {
				proptest::prop_assert!(estimate.kind(Kind::ResetMap).bytes >= kraus_map(1, 2, gpu));
			}
			Ok(())
		}
		/// Each id addresses the resource for its key, observed by applying it.
		fn check_addresses(
			&self,
			pools: &mut Pools,
			fixtures: &Fixtures,
			environment: &Environment,
		) -> std::result::Result<(), TestCaseError> {
			let count = QubitCount::new(WIDTH).map_err(fail)?;
			let mut state = environment.state_vector(count).map_err(fail)?;
			for ((index, profile), id) in &self.matrices {
				// Under its own profile the matrix maps |0> to its first column. Under any
				// other it would leave the state alone.
				let matrix = fixtures.matrix(*index);
				let basis = prepare_controls(&mut state, profile, 0).map_err(fail)?;
				let wires = (0..matrix.num_qubits())
					.chain(FIRST_CONTROL..FIRST_CONTROL.saturating_add(profile.len()))
					.map(i32::try_from)
					.collect::<std::result::Result<Vec<_>, _>>()
					.map_err(fail)?;
				let handle = pools.matrix(*id).map_err(fail)?;
				execution::execute_matrix(handle, &mut state, &wires, false).map_err(fail)?;
				let amplitude = state.amplitude(basis).map_err(fail)?;
				let expected = matrix.view()[(0, 0)];
				proptest::prop_assert!(close(amplitude, expected));
			}
			for (&index, (id, profiles)) in &self.oracles {
				// From |010>: X moves all of it, H on qubit 0 keeps 1/sqrt(2), and the
				// nested call's control on qubit 2 is off.
				let expected = [0.0, std::f64::consts::FRAC_1_SQRT_2, 1.0][index];
				let targets = (0..fixtures.oracle(index).num_qubits()).collect::<Vec<_>>();
				for profile in profiles {
					let basis = prepare_controls(&mut state, profile, 0b010).map_err(fail)?;
					let controls = (FIRST_CONTROL..)
						.zip(profile)
						.map(|(qubit, &positive)| QuantumControl { qubit, positive })
						.collect::<Vec<_>>();
					pools
						.run_oracle(*id, &targets, &controls, false, &mut state)
						.map_err(fail)?;
					let amplitude = state.amplitude(basis).map_err(fail)?;
					proptest::prop_assert!(close(amplitude, Complex64::new(expected, 0.0)));
				}
			}
			let count = QubitCount::new(2).map_err(fail)?;
			let mut density = environment.density_matrix(count).map_err(fail)?;
			for (&index, id) in &self.channels {
				// The fixtures differ in width, and a native map takes only its own.
				let width = fixtures.channel_width(index);
				let map = pools.channel(*id).map_err(fail)?;
				quest_sys::mix_kraus_map(density.pin(), &[0, 1][..width], map).map_err(fail)?;
			}
			if let Some(id) = self.reset {
				density.init_zero().map_err(fail)?;
				density.x(0).map_err(fail)?;
				let map = pools.reset(id).map_err(fail)?;
				quest_sys::mix_kraus_map(density.pin(), &[0], map).map_err(fail)?;
				let ground = density.entry(0, 0).map_err(fail)?;
				proptest::prop_assert!(close(ground, Complex64::new(1.0, 0.0)));
			}
			Ok(())
		}
	}
	fn close(actual: Complex64, expected: Complex64) -> bool {
		std::ops::Sub::sub(actual, expected).norm() < 1e-12
	}
	/// The basis state `targets` with the controls set to `profile`; returns its index.
	fn prepare_controls(
		state: &mut Register<'_, crate::StateVector>,
		profile: &[bool],
		targets: usize,
	) -> crate::Result<usize> {
		state.init_zero()?;
		let basis = (FIRST_CONTROL..)
			.zip(profile)
			.filter(|(_, positive)| **positive)
			.fold(targets, |basis, (qubit, _)| basis | 1 << qubit);
		for qubit in (0..WIDTH).filter(|qubit| basis & 1 << qubit != 0) {
			state.x(qubit)?;
		}
		Ok(basis)
	}
	/// Run one property over random walks, each against a CPU or a GPU snapshot: the
	/// estimate allows for a device copy whenever the snapshot says GPU.
	pub fn check_random_walks<S: proptest::strategy::Strategy>(
		walk: S,
		property: impl Fn(Vec<S::Value>, bool) -> std::result::Result<(), TestCaseError>,
	) -> googletest::Result<()> {
		use proptest::test_runner::{Config, TestRunner};
		let mut runner = TestRunner::new(Config {
			cases: 64,
			..Config::default()
		});
		let strategy = (proptest::collection::vec(walk, 0..32), proptest::bool::ANY);
		if let Err(failure) = runner.run(&strategy, |(plan, gpu)| property(plan, gpu)) {
			return fail!("{failure}");
		}
		Ok(())
	}

	/// Missed-dedup and missing-kind checks: one walk of random requests over every kind,
	/// pure admission, then materialization against the estimate. The region walk has the
	/// same property in `execution`, with conditionals. It compares with `QuEST`'s storage
	/// layout; it does not verify that layout (ADR-0002).
	#[gtest]
	fn the_estimate_covers_every_materialized_handle_of_its_kind() -> googletest::Result<()> {
		let environment = Environment::builder().build()?;
		let fixtures = fixtures()?;
		check_random_walks(request(), |plan, gpu| {
			let mut snapshot = inputs(usize::MAX);
			snapshot.gpu = gpu;
			let mut requests = Requests::new(&snapshot, WIDTH).map_err(fail)?;
			let mut ids = ReturnedIds::default();
			for request in plan {
				match request {
					Request::Matrix(index, profile) => {
						let id = requests
							.matrix(fixtures.matrix(index), &profile)
							.map_err(fail)?;
						ids.matrix(index, profile, id)?;
					}
					Request::Channel(index) => {
						let id = requests.channel(fixtures.channel(index)).map_err(fail)?;
						ids.channel(index, id)?;
					}
					Request::Reset => ids.reset(requests.reset().map_err(fail)?),
					Request::Oracle(index, profile) => {
						let id = requests
							.oracle(fixtures.oracle(index), &profile)
							.map_err(fail)?;
						ids.oracle(index, profile, id)?;
					}
					Request::Scratch(bytes) => requests.scratch(bytes).map_err(fail)?,
					Request::Fixed(bytes) => requests.fixed(bytes).map_err(fail)?,
				}
			}
			ids.check(requests, &fixtures, &environment, gpu)
		})
	}
}
