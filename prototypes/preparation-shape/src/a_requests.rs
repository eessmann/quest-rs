//! # Design A: a requests value (closed kinds, walk once, typed ids)
//!
//! The owner walks its plan **once** into [`Requests`]. Each request returns a typed id
//! (`MatrixId`, `ChannelId`, `ResetId`, `OracleId`), so the owner builds its prepared ops
//! in that same walk and stores the ids. Dedup lives here, so the same key gives the same id.
//!
//! - **Preparation admission** is [`Requests::admit`]: pure, over the requests and the
//!   [`PreparationInputs`] snapshot the caller read once. The caller reserves.
//! - **Materialize** is [`Admitted::materialize`]: it only allocates native handles into
//!   [`Pools`], indexed by the ids the walk already stored. Nothing else can fail there.
//! - **Stamp**: [`Stamp`] (shape) and [`NumericalStamp`] (shape plus frozen fingerprint).
//!   Run admission returns a proof-only [`RunToken`]. The zeroed bits become retained
//!   scratch, so the token carries nothing owner-specific.
//! - **Measured entries**: [`Measured<T>`] owns its value and its charge. It is reserved
//!   at an upper bound, allocated, then shrunk to the value's own measured bytes.
use crate::domain::*;
use std::collections::{BTreeMap, BTreeSet};
use std::ops::{Deref, DerefMut};

// ===================================================================== pure inputs

/// What preparation admission reads from the environment, read once by the caller.
/// A collective caller passes the fingerprint its ranks agreed on.
#[derive(Clone, Copy, Debug)]
pub struct PreparationInputs {
	pub fingerprint: Fingerprint,
	pub available: usize,
	pub gpu: bool,
}
impl RuntimeResources {
	/// The one native read preparation needs.
	pub fn preparation_inputs(&self) -> Result<PreparationInputs> {
		Ok(PreparationInputs {
			fingerprint: read_native_fingerprint()?,
			available: self.available(),
			gpu: self.gpu,
		})
	}
	/// The one native read run admission needs, and only numerical stamps need it.
	pub fn fingerprint(&self) -> Result<Fingerprint> {
		read_native_fingerprint()
	}
}
pub fn admit_fingerprint(fingerprint: &Fingerprint) -> Result<()> {
	if !fingerprint.round_to_nearest || fingerprint.flush_to_zero {
		return Err(Error::Unsupported("round-to-nearest with gradual underflow is required"));
	}
	Ok(())
}

// ===================================================================== kinds and ids

/// The closed set of ledger kinds. Matching owners use only `Measured`, outside this table.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
	MatrixVariant,
	KrausChannel,
	ResetMap,
	OracleBodies,
	Scratch,
	Fixed,
}
/// Kinds whose "actual" is QuEST's layout of a materialized handle.
pub const NATIVE_KINDS: [Kind; 3] = [Kind::MatrixVariant, Kind::KrausChannel, Kind::ResetMap];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MatrixId(u32);
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChannelId(u32);
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OracleId(u32);
/// One reset map per owner, so the id carries no index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResetId(());

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Entry {
	pub count: usize,
	pub bytes: usize,
}
#[derive(Clone, Debug, Default)]
pub struct Estimate {
	pub kinds: BTreeMap<Kind, Entry>,
	pub total: usize,
}

// ===================================================================== requests

struct OracleBody {
	fragment: OracleFragment,
	profiles: BTreeSet<Vec<bool>>,
}
/// Requests in, ids out. Every request is charged against the available budget as it is
/// made, so the walk's own Rust allocations never run past the budget.
pub struct Requests {
	inputs: PreparationInputs,
	width: usize,
	matrices: Vec<(NumericalOperator, Vec<bool>)>,
	matrix_ids: BTreeMap<(usize, Vec<bool>), MatrixId>,
	channels: Vec<Kraus>,
	channel_ids: BTreeMap<usize, ChannelId>,
	reset: bool,
	oracles: Vec<OracleBody>,
	oracle_depth: usize,
	estimate: Estimate,
}
impl Requests {
	/// Numerical policy is checked first: an owner whose fingerprint is not admissible never walks.
	pub fn new(inputs: &PreparationInputs, width: usize) -> Result<Self> {
		admit_fingerprint(&inputs.fingerprint)?;
		Ok(Self {
			inputs: *inputs,
			width,
			matrices: Vec::new(),
			matrix_ids: BTreeMap::new(),
			channels: Vec::new(),
			channel_ids: BTreeMap::new(),
			reset: false,
			oracles: Vec::new(),
			oracle_depth: 0,
			estimate: Estimate::default(),
		})
	}
	fn charge(&mut self, kind: Kind, count: usize, bytes: usize) -> Result<()> {
		let total = self.estimate.total.checked_add(bytes).ok_or(Error::Overflow)?;
		if total > self.inputs.available {
			return Err(Error::Budget {
				requested: total,
				available: self.inputs.available,
			});
		}
		let entry = self.estimate.kinds.entry(kind).or_default();
		entry.count += count;
		entry.bytes += bytes;
		self.estimate.total = total;
		Ok(())
	}
	pub fn matrix(&mut self, matrix: &NumericalOperator, profile: &[bool]) -> Result<MatrixId> {
		if let Some(residual) = matrix.unitary_residual()
			&& residual > self.inputs.fingerprint.validation_epsilon
		{
			return Err(Error::Value("unitary evidence exceeds native validation epsilon"));
		}
		let key = (matrix.storage_identity(), profile.to_vec());
		if let Some(&id) = self.matrix_ids.get(&key) {
			return Ok(id);
		}
		self.charge(Kind::MatrixVariant, 1, matrix_estimate(matrix, profile, self.inputs.gpu)?)?;
		let id = MatrixId(u32::try_from(self.matrices.len()).map_err(|_| Error::Overflow)?);
		self.matrices.push((matrix.clone(), key.1.clone()));
		self.matrix_ids.insert(key, id);
		Ok(id)
	}
	/// Dedup by channel identity. Today `PreparedRegion` allocates one per instruction.
	pub fn channel(&mut self, kraus: &Kraus) -> Result<ChannelId> {
		let key = kraus.as_ptr().addr();
		if let Some(&id) = self.channel_ids.get(&key) {
			return Ok(id);
		}
		for operator in kraus.iter() {
			if operator.unitary_residual().is_some_and(|r| r > self.inputs.fingerprint.validation_epsilon) {
				return Err(Error::Value("unitary evidence exceeds native validation epsilon"));
			}
		}
		self.charge(Kind::KrausChannel, 1, kraus_estimate(kraus, self.inputs.gpu)?)?;
		let id = ChannelId(u32::try_from(self.channels.len()).map_err(|_| Error::Overflow)?);
		self.channels.push(kraus.clone());
		self.channel_ids.insert(key, id);
		Ok(id)
	}
	/// One reset map per owner. Today `PreparedRegion` allocates one per `Reset`.
	pub fn reset(&mut self) -> Result<ResetId> {
		if !self.reset {
			self.charge(Kind::ResetMap, 1, 1024)?;
			self.reset = true;
		}
		Ok(ResetId(()))
	}
	/// Composite kind: discovery records the body and every control profile it is reached
	/// under, including nested calls. Its matrix variants are requested at `admit`, when
	/// every profile is known, and they share dedup with ordinary matrices.
	pub fn oracle(&mut self, fragment: &OracleFragment, profile: &[bool]) -> Result<OracleId> {
		self.discover(fragment, profile, 1)
	}
	fn discover(&mut self, fragment: &OracleFragment, profile: &[bool], depth: usize) -> Result<OracleId> {
		if depth > 64 || profile.len() + fragment.num_qubits > self.width {
			return Err(Error::Value("oracle interface exceeds register or nesting bounds"));
		}
		self.oracle_depth = self.oracle_depth.max(depth);
		let index = match self.oracles.iter().position(|b| b.fragment.shares_storage_with(fragment)) {
			Some(index) => index,
			None => {
				self.charge(Kind::OracleBodies, 1, 256 + 256 * fragment.operations().len())?;
				self.oracles.push(OracleBody {
					fragment: fragment.clone(),
					profiles: BTreeSet::new(),
				});
				self.oracles.len() - 1
			}
		};
		if self.oracles[index].profiles.insert(profile.to_vec()) {
			self.charge(Kind::OracleBodies, 0, 128 + profile.len())?;
			for operation in fragment.operations().to_vec() {
				if let Operation::Oracle { fragment: inner, controls, .. } = operation {
					let nested: Vec<bool> = profile.iter().copied().chain(crate::domain::profile(&controls)).collect();
					self.discover(&inner, &nested, depth + 1)?;
				}
			}
		}
		Ok(OracleId(u32::try_from(index).map_err(|_| Error::Overflow)?))
	}
	/// Control and target buffers, oracle frames, retained run scratch.
	pub fn scratch(&mut self, bytes: usize) -> Result<()> {
		self.charge(Kind::Scratch, 0, bytes)
	}
	/// IR, source and provenance bytes, and per-instruction slots.
	pub fn fixed(&mut self, bytes: usize) -> Result<()> {
		self.charge(Kind::Fixed, 0, bytes)
	}
	/// Pure preparation admission: expand oracle profiles into matrix variants and size the
	/// oracle frames. Fails only on budget, policy or overflow. Allocates nothing native.
	pub fn admit(mut self) -> Result<Admitted> {
		let mut variants = Vec::with_capacity(self.oracles.len());
		for index in 0..self.oracles.len() {
			let fragment = self.oracles[index].fragment.clone();
			let profiles: Vec<Vec<bool>> = self.oracles[index].profiles.iter().cloned().collect();
			let mut body = BTreeMap::new();
			for (position, operation) in fragment.operations().iter().enumerate() {
				if let Operation::Numerical { matrix, controls, .. } = operation {
					for outer in &profiles {
						let signed: Vec<bool> = outer.iter().copied().chain(profile(controls)).collect();
						body.insert((position, outer.clone()), self.matrix(matrix, &signed)?);
					}
				}
			}
			variants.push(body);
		}
		if !self.oracles.is_empty() {
			self.scratch(self.width * (self.oracle_depth + 2) * 128)?;
		}
		Ok(Admitted {
			requests: self,
			oracle_variants: variants,
		})
	}
}
fn matrix_estimate(matrix: &NumericalOperator, profile: &[bool], gpu: bool) -> Result<usize> {
	let dimension = matrix
		.dimension()
		.checked_shl(u32::try_from(profile.len()).map_err(|_| Error::Overflow)?)
		.ok_or(Error::Overflow)?;
	let elements = if matrix.is_diagonal() { dimension } else { dimension.checked_mul(dimension).ok_or(Error::Overflow)? };
	elements
		.checked_mul(if gpu { 64 } else { 32 })
		.and_then(|n| n.checked_add(256 + 5 * profile.len()))
		.ok_or(Error::Overflow)
}
fn kraus_estimate(kraus: &Kraus, gpu: bool) -> Result<usize> {
	let dimension = kraus.first().ok_or(Error::Value("empty Kraus channel"))?.dimension();
	let square = dimension.checked_mul(dimension).ok_or(Error::Overflow)?;
	square
		.checked_mul(square)
		.and_then(|n| n.checked_mul(if gpu { 32 } else { 16 }))
		.and_then(|n| n.checked_add(square * kraus.len() * 16 + 256))
		.ok_or(Error::Overflow)
}

// ===================================================================== admitted → pools

/// The admitted state: requests and estimate, no native handles. Owned by the
/// owner's admitted phase (`AdmittedPlan`) beside the caller's reservation.
pub struct Admitted {
	requests: Requests,
	oracle_variants: Vec<BTreeMap<(usize, Vec<bool>), MatrixId>>,
}
impl Admitted {
	pub fn bytes(&self) -> usize {
		self.requests.estimate.total
	}
	pub fn estimate(&self) -> &Estimate {
		&self.requests.estimate
	}
	/// Density is required exactly when a Kraus channel was requested: the stamp reads it here.
	pub fn requires_density(&self) -> bool {
		!self.requests.channels.is_empty()
	}
	/// Allocate native handles only. Runs after a collective commit point.
	pub fn materialize(self) -> Result<Pools> {
		let gpu = self.requests.inputs.gpu;
		let mut pools = Pools {
			matrices: Vec::with_capacity(self.requests.matrices.len()),
			channels: Vec::with_capacity(self.requests.channels.len()),
			reset: None,
			oracle_variants: self.oracle_variants,
		};
		for (matrix, profile) in &self.requests.matrices {
			pools.matrices.push(native_matrix(matrix, profile, gpu)?);
		}
		for kraus in &self.requests.channels {
			pools.channels.push(native_kraus(kraus, gpu)?);
		}
		if self.requests.reset {
			pools.reset = Some(native_reset_map(gpu)?);
		}
		Ok(pools)
	}
}
/// Materialized native handles, addressed by the ids the walk stored.
pub struct Pools {
	matrices: Vec<NativeHandle>,
	channels: Vec<NativeHandle>,
	reset: Option<NativeHandle>,
	oracle_variants: Vec<BTreeMap<(usize, Vec<bool>), MatrixId>>,
}
impl Pools {
	pub fn matrix(&self, id: MatrixId) -> &NativeHandle {
		&self.matrices[id.0 as usize]
	}
	pub fn channel(&self, id: ChannelId) -> &NativeHandle {
		&self.channels[id.0 as usize]
	}
	pub fn reset(&self, _: ResetId) -> &NativeHandle {
		self.reset.as_ref().expect("a ResetId exists only if a reset map was requested")
	}
	pub fn oracle_variant(&self, body: OracleId, operation: usize, profile: &[bool]) -> Option<&NativeHandle> {
		let id = self.oracle_variants[body.0 as usize].get(&(operation, profile.to_vec()))?;
		Some(self.matrix(*id))
	}
	/// For the property test: QuEST's layout of every materialized handle, per kind.
	pub fn actual(&self) -> BTreeMap<Kind, Entry> {
		let mut out = BTreeMap::new();
		for (kind, handles) in [
			(Kind::MatrixVariant, self.matrices.iter().collect::<Vec<_>>()),
			(Kind::KrausChannel, self.channels.iter().collect()),
			(Kind::ResetMap, self.reset.iter().collect()),
		] {
			out.insert(
				kind,
				Entry {
					count: handles.len(),
					bytes: handles.iter().map(|h| h.layout_bytes).sum(),
				},
			);
		}
		out
	}
}

// ===================================================================== stamp and run admission

/// What run admission compares. Both register types give one, so the stamp needs no
/// generics: in the real code, `ExecutionContext::Register` requires `shape()`.
#[derive(Clone, Copy)]
pub struct RegisterShape<'env> {
	environment: &'env RuntimeResources,
	width: usize,
	density: bool,
}
pub trait Shaped<'env> {
	fn shape(&self) -> RegisterShape<'env>;
}
impl<'env, K: RegisterKind> Shaped<'env> for Register<'env, K> {
	fn shape(&self) -> RegisterShape<'env> {
		RegisterShape {
			environment: self.resources(),
			width: self.num_qubits(),
			density: self.is_density(),
		}
	}
}
impl<'env> Shaped<'env> for CollectiveRegister<'env> {
	fn shape(&self) -> RegisterShape<'env> {
		self.inner.shape()
	}
}

/// Environment, width and register kind. Matching owners and `ReplayGateExecutor` use this alone.
pub struct Stamp<'env> {
	environment: &'env RuntimeResources,
	width: usize,
	density: bool,
}
impl<'env> Stamp<'env> {
	pub fn new(environment: &'env RuntimeResources, width: usize, density: bool) -> Self {
		Self {
			environment,
			width,
			density,
		}
	}
	pub fn requires_density(&self) -> bool {
		self.density
	}
	pub fn environment(&self) -> &'env RuntimeResources {
		self.environment
	}
	fn check(&self, register: RegisterShape<'_>) -> Result<()> {
		if !std::ptr::eq(self.environment, register.environment)
			|| self.width != register.width
			|| (self.density && !register.density)
		{
			return Err(Error::RegisterMismatch);
		}
		Ok(())
	}
	/// Run admission for an owner that froze no fingerprint. Pure.
	pub fn admit_run(&self, register: RegisterShape<'_>) -> Result<RunToken<'env>> {
		self.check(register)?;
		Ok(self.token(register.density))
	}
	fn token(&self, density: bool) -> RunToken<'env> {
		RunToken {
			environment: self.environment,
			width: self.width,
			density,
		}
	}
	/// Preparation admission for a composite: every part's stamp must be covered by the
	/// root's, so the root's token is valid for every part and the parts never fail on
	/// identity during a run.
	pub fn covers(&self, part: &Stamp<'_>) -> Result<()> {
		if !std::ptr::eq(self.environment, part.environment) || self.width != part.width || (part.density && !self.density) {
			return Err(Error::RegisterMismatch);
		}
		Ok(())
	}
	/// A part accepts its parent's token instead of admitting again. Debug check only.
	pub fn accepts(&self, token: &RunToken<'_>) -> bool {
		std::ptr::eq(self.environment, token.environment) && self.width == token.width && (token.density || !self.density)
	}
}
/// For owners whose resources passed numerical admission: `PreparedRegion`,
/// `PreparedProgram`, `PreparedAmplitudes`. Its run admission cannot be called without
/// the current fingerprint.
pub struct NumericalStamp<'env> {
	shape: Stamp<'env>,
	fingerprint: Fingerprint,
}
impl<'env> NumericalStamp<'env> {
	/// The register kind comes from what the ledger admitted, not from a hand-written check.
	pub fn new(environment: &'env RuntimeResources, width: usize, admitted: &Admitted, inputs: &PreparationInputs) -> Self {
		Self {
			shape: Stamp::new(environment, width, admitted.requires_density()),
			fingerprint: inputs.fingerprint,
		}
	}
	pub fn shape(&self) -> &Stamp<'env> {
		&self.shape
	}
	fn check_fingerprint(&self, current: &Fingerprint) -> Result<()> {
		if *current != self.fingerprint {
			return Err(Error::ConfigurationChanged);
		}
		Ok(())
	}
	/// Run admission against a register. Pure: the caller reads the fingerprint.
	pub fn admit_run(&self, register: RegisterShape<'_>, current: &Fingerprint) -> Result<RunToken<'env>> {
		self.shape.check(register)?;
		self.check_fingerprint(current)?;
		Ok(self.shape.token(register.density))
	}
	/// Environment-only run admission, for an owner that creates its own register of the
	/// stamp's shape (`sample_zeroed`). Runs before any storage, seeding or register.
	pub fn admit_environment(&self, current: &Fingerprint) -> Result<RunToken<'env>> {
		self.check_fingerprint(current)?;
		Ok(self.shape.token(self.shape.density))
	}
	pub fn accepts(&self, token: &RunToken<'_>) -> bool {
		self.shape.accepts(token)
	}
	/// Shape coverage, plus the same frozen fingerprint.
	pub fn covers(&self, part: &NumericalStamp<'_>) -> Result<()> {
		self.shape.covers(&part.shape)?;
		if self.fingerprint != part.fingerprint {
			return Err(Error::ConfigurationChanged);
		}
		Ok(())
	}
}

/// Proof that run admission passed for registers of one shape in one environment.
/// Unforgeable (private fields, minted only by a stamp), not `Clone`, and it borrows
/// neither the register nor the owner, so an effect can hold `&mut` on both beside it.
/// Parts of an owner tree take `&RunToken`.
pub struct RunToken<'env> {
	environment: &'env RuntimeResources,
	width: usize,
	density: bool,
}
impl RunToken<'_> {
	/// Debug check at native entry: the register is one this token admitted.
	pub fn is_for(&self, register: RegisterShape<'_>) -> bool {
		std::ptr::eq(self.environment, register.environment) && self.width == register.width && self.density == register.density
	}
}

// ===================================================================== measured entries

/// Rust capacities a measured entry reports after allocation.
pub trait Retained {
	fn retained_bytes(&self) -> usize;
}
impl Retained for NativeControls {
	fn retained_bytes(&self) -> usize {
		NativeControls::retained_bytes(self)
	}
}
impl<T> Retained for Vec<T> {
	fn retained_bytes(&self) -> usize {
		self.capacity() * size_of::<T>()
	}
}
/// A value and its charge, together. Dropping the value releases the charge.
pub struct Measured<'env, T> {
	value: T,
	reservation: Reservation<'env>,
}
impl<'env, T: Retained> Measured<'env, T> {
	/// Reserve `upper`, allocate, then shrink to what the value reports. Growth is an error:
	/// the bound was wrong, and the allocation is dropped before the error returns.
	pub fn new(resources: &'env RuntimeResources, upper: usize, allocate: impl FnOnce() -> Result<T>) -> Result<Self> {
		let mut reservation = resources.reserve(upper)?;
		let value = allocate()?;
		reservation.shrink_to(value.retained_bytes())?;
		Ok(Self { value, reservation })
	}
	pub fn bytes(&self) -> usize {
		self.reservation.bytes()
	}
}
impl<T> Deref for Measured<'_, T> {
	type Target = T;
	fn deref(&self) -> &T {
		&self.value
	}
}
impl<T> DerefMut for Measured<'_, T> {
	fn deref_mut(&mut self) -> &mut T {
		&mut self.value
	}
}
