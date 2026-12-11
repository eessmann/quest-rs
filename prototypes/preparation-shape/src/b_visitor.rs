//! # Design B: one walk function, run twice through a ledger seam (open kinds)
//!
//! The owner implements [`Walk`] once, generic over a [`Ledger`]. The ledger has two
//! adapters, so the seam is real:
//! - [`Estimator`] sums and dedups estimates against the budget;
//! - [`Materializer`] allocates handles.
//!
//! [`admit`] runs the walk with the estimator and discards the ops. [`materialize`] runs it
//! again with the materializer and keeps them. Kinds are open: anything implementing
//! [`ResourceKind`] can be requested, so QSVT could add one.
//!
//! - **Stamp**: one [`Stamp`] with an optional fingerprint. Run admission is closure-scoped:
//!   [`Stamp::run`] hands the body a branded [`RunToken`] that carries the owner's payload
//!   (the zeroed bits) and cannot leave the closure.
//! - **Measured entries**: today's explicit shape, with `resize` renamed `shrink_to`.
use crate::domain::*;
use std::any::{Any, TypeId};
use std::collections::BTreeMap;
use std::marker::PhantomData;

// ===================================================================== open kinds

pub trait ResourceKind: 'static {
	const NAME: &'static str;
	type Request;
	type Key: Ord + 'static;
	type Handle: 'static;
	fn key(request: &Self::Request) -> Self::Key;
	fn estimate(request: &Self::Request, gpu: bool) -> Result<usize>;
	fn allocate(request: &Self::Request, gpu: bool) -> Result<Self::Handle>;
}
pub struct Id<K>(u32, PhantomData<fn() -> K>);
impl<K> Clone for Id<K> {
	fn clone(&self) -> Self {
		*self
	}
}
impl<K> Copy for Id<K> {}
impl<K> std::fmt::Debug for Id<K> {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		write!(f, "Id({})", self.0)
	}
}

pub struct MatrixVariant;
impl ResourceKind for MatrixVariant {
	const NAME: &'static str = "matrix variant";
	type Request = (NumericalOperator, Vec<bool>);
	type Key = (usize, Vec<bool>);
	type Handle = NativeHandle;
	fn key((matrix, profile): &Self::Request) -> Self::Key {
		(matrix.storage_identity(), profile.clone())
	}
	fn estimate((matrix, profile): &Self::Request, gpu: bool) -> Result<usize> {
		let dimension = matrix.dimension() << profile.len();
		let elements = if matrix.is_diagonal() { dimension } else { dimension * dimension };
		Ok(elements * if gpu { 64 } else { 32 } + 256 + 5 * profile.len())
	}
	fn allocate((matrix, profile): &Self::Request, gpu: bool) -> Result<NativeHandle> {
		native_matrix(matrix, profile, gpu)
	}
}
pub struct KrausChannel;
impl ResourceKind for KrausChannel {
	const NAME: &'static str = "Kraus channel";
	type Request = Kraus;
	type Key = usize;
	type Handle = NativeHandle;
	fn key(kraus: &Kraus) -> usize {
		kraus.as_ptr().addr()
	}
	fn estimate(kraus: &Kraus, gpu: bool) -> Result<usize> {
		let square = kraus[0].dimension().pow(2);
		Ok(square * square * if gpu { 32 } else { 16 } + square * kraus.len() * 16 + 256)
	}
	fn allocate(kraus: &Kraus, gpu: bool) -> Result<NativeHandle> {
		native_kraus(kraus, gpu)
	}
}
pub struct ResetMap;
impl ResourceKind for ResetMap {
	const NAME: &'static str = "reset map";
	type Request = ();
	type Key = ();
	type Handle = NativeHandle;
	fn key(_: &()) {}
	fn estimate(_: &(), _: bool) -> Result<usize> {
		Ok(1024)
	}
	fn allocate(_: &(), gpu: bool) -> Result<NativeHandle> {
		native_reset_map(gpu)
	}
}

// ===================================================================== the seam

pub trait Ledger {
	fn request<K: ResourceKind>(&mut self, request: K::Request) -> Result<Id<K>>;
	/// Oracle bodies cannot be a plain kind: their matrix variants depend on every
	/// profile the whole walk reaches, so each adapter expands them in `finish`.
	fn oracle(&mut self, fragment: &OracleFragment, profile: &[bool]) -> Result<u32>;
	fn fixed(&mut self, bytes: usize) -> Result<()>;
}
/// The owner's one walk. A generic method, so it must be a trait impl, not a closure.
pub trait Walk {
	type Ops;
	fn walk<L: Ledger>(&self, ledger: &mut L) -> Result<Self::Ops>;
}

#[derive(Default)]
struct Keys(BTreeMap<TypeId, Box<dyn Any>>);
impl Keys {
	fn get<K: ResourceKind>(&mut self) -> &mut BTreeMap<K::Key, u32> {
		self.0
			.entry(TypeId::of::<K>())
			.or_insert_with(|| Box::new(BTreeMap::<K::Key, u32>::new()))
			.downcast_mut()
			.expect("one key table per kind")
	}
}
#[derive(Default)]
struct OracleTable {
	bodies: Vec<(OracleFragment, std::collections::BTreeSet<Vec<bool>>)>,
}
impl OracleTable {
	fn include(&mut self, fragment: &OracleFragment, profile: &[bool]) -> (u32, bool) {
		let index = match self.bodies.iter().position(|(f, _)| f.shares_storage_with(fragment)) {
			Some(index) => index,
			None => {
				self.bodies.push((fragment.clone(), Default::default()));
				self.bodies.len() - 1
			}
		};
		let new = self.bodies[index].1.insert(profile.to_vec());
		(index as u32, new)
	}
}

/// Adapter 1: estimate, dedup, budget. Never allocates a handle.
pub struct Estimator {
	fingerprint: Fingerprint,
	available: usize,
	gpu: bool,
	keys: Keys,
	oracles: OracleTable,
	pub kinds: BTreeMap<&'static str, (usize, usize)>,
	pub total: usize,
}
impl Estimator {
	fn charge(&mut self, kind: &'static str, count: usize, bytes: usize) -> Result<()> {
		self.total = self.total.checked_add(bytes).ok_or(Error::Overflow)?;
		if self.total > self.available {
			return Err(Error::Budget {
				requested: self.total,
				available: self.available,
			});
		}
		let entry = self.kinds.entry(kind).or_default();
		entry.0 += count;
		entry.1 += bytes;
		Ok(())
	}
}
impl Ledger for Estimator {
	fn request<K: ResourceKind>(&mut self, request: K::Request) -> Result<Id<K>> {
		let key = K::key(&request);
		let next = self.keys.get::<K>().len() as u32;
		if let Some(&id) = self.keys.get::<K>().get(&key) {
			return Ok(Id(id, PhantomData));
		}
		let _ = self.fingerprint; // unitary-evidence checks would read it here
		self.charge(K::NAME, 1, K::estimate(&request, self.gpu)?)?;
		self.keys.get::<K>().insert(key, next);
		Ok(Id(next, PhantomData))
	}
	fn oracle(&mut self, fragment: &OracleFragment, profile: &[bool]) -> Result<u32> {
		let (index, new) = self.oracles.include(fragment, profile);
		if new {
			self.charge("oracle bodies", 1, 256 + 256 * fragment.operations().len())?;
		}
		Ok(index)
	}
	fn fixed(&mut self, bytes: usize) -> Result<()> {
		self.charge("fixed", 0, bytes)
	}
}

/// Adapter 2: allocate. Its pools are type-erased because the kinds are open.
pub struct Materializer {
	gpu: bool,
	keys: Keys,
	oracles: OracleTable,
	pools: Pools,
}
#[derive(Default)]
pub struct Pools(BTreeMap<TypeId, Box<dyn Any>>);
impl Pools {
	fn vec<K: ResourceKind>(&mut self) -> &mut Vec<K::Handle> {
		self.0
			.entry(TypeId::of::<K>())
			.or_insert_with(|| Box::new(Vec::<K::Handle>::new()))
			.downcast_mut()
			.expect("one pool per kind")
	}
	/// Every dispatch downcasts.
	pub fn get<K: ResourceKind>(&self, id: Id<K>) -> Result<&K::Handle> {
		self.0
			.get(&TypeId::of::<K>())
			.and_then(|pool| pool.downcast_ref::<Vec<K::Handle>>())
			.and_then(|pool| pool.get(id.0 as usize))
			.ok_or(Error::Value("invalid prepared resource id"))
	}
}
impl Ledger for Materializer {
	fn request<K: ResourceKind>(&mut self, request: K::Request) -> Result<Id<K>> {
		let key = K::key(&request);
		if let Some(&id) = self.keys.get::<K>().get(&key) {
			return Ok(Id(id, PhantomData));
		}
		let handle = K::allocate(&request, self.gpu)?;
		let pool = self.pools.vec::<K>();
		let id = pool.len() as u32;
		pool.push(handle);
		self.keys.get::<K>().insert(key, id);
		Ok(Id(id, PhantomData))
	}
	fn oracle(&mut self, fragment: &OracleFragment, profile: &[bool]) -> Result<u32> {
		Ok(self.oracles.include(fragment, profile).0)
	}
	fn fixed(&mut self, _bytes: usize) -> Result<()> {
		Ok(())
	}
}

thread_local! { pub static WALKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }

/// Preparation admission: the walk, with the estimator. The ops are built and dropped.
pub fn admit<W: Walk>(owner: &W, fingerprint: &Fingerprint, available: usize, gpu: bool) -> Result<Estimator> {
	crate::a_requests::admit_fingerprint(fingerprint)?;
	let mut estimator = Estimator {
		fingerprint: *fingerprint,
		available,
		gpu,
		keys: Keys::default(),
		oracles: OracleTable::default(),
		kinds: BTreeMap::new(),
		total: 0,
	};
	WALKS.with(|w| w.set(w.get() + 1));
	let _discarded = owner.walk(&mut estimator)?;
	Ok(estimator)
}
/// Materialize: the same walk again, with the materializer. Any non-native failure in the
/// walk now happens after a collective commit point.
pub fn materialize<W: Walk>(owner: &W, gpu: bool) -> Result<(Pools, W::Ops)> {
	let mut materializer = Materializer {
		gpu,
		keys: Keys::default(),
		oracles: OracleTable::default(),
		pools: Pools::default(),
	};
	WALKS.with(|w| w.set(w.get() + 1));
	let ops = owner.walk(&mut materializer)?;
	Ok((materializer.pools, ops))
}

// ===================================================================== stamp: closure-scoped token

pub struct Stamp<'env> {
	environment: &'env RuntimeResources,
	width: usize,
	density: bool,
	fingerprint: Option<Fingerprint>,
}
/// Branded by an invariant lifetime: it cannot leave `Stamp::run`'s closure.
pub struct RunToken<'t, P> {
	pub payload: P,
	_brand: PhantomData<fn(&'t ()) -> &'t ()>,
}
impl<'env> Stamp<'env> {
	pub fn new(environment: &'env RuntimeResources, width: usize, density: bool, fingerprint: Option<Fingerprint>) -> Self {
		Self {
			environment,
			width,
			density,
			fingerprint,
		}
	}
	pub fn requires_density(&self) -> bool {
		self.density
	}
	/// `register` is `None` for the environment-only entry (`sample_zeroed`). `current` must be
	/// `Some` exactly when this stamp froze a fingerprint; that is a run-time rule here.
	pub fn run<P, R>(
		&self,
		register: Option<(&RuntimeResources, usize, bool)>,
		current: Option<&Fingerprint>,
		payload: impl FnOnce() -> Result<P>,
		body: impl for<'t> FnOnce(RunToken<'t, P>) -> R,
	) -> Result<R> {
		if let Some((environment, width, density)) = register
			&& (!std::ptr::eq(environment, self.environment) || width != self.width || (self.density && !density))
		{
			return Err(Error::RegisterMismatch);
		}
		match (self.fingerprint, current) {
			(Some(frozen), Some(current)) if frozen != *current => return Err(Error::ConfigurationChanged),
			(Some(_), None) => return Err(Error::Value("numerical stamp needs the current fingerprint")),
			_ => {}
		}
		Ok(body(RunToken {
			payload: payload()?,
			_brand: PhantomData,
		}))
	}
}
