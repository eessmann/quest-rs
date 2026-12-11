//! PROTOTYPE stubs with the real names, so the call sites read like the real ones.
//!
//! Native handles are fakes that report the bytes "QuEST's layout" would give
//! them. That is the "actual" side of the estimate ≥ actual property.
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::marker::PhantomData;
use std::sync::Arc;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Clone, PartialEq)]
pub enum Error {
	Overflow,
	Budget { requested: usize, available: usize },
	Unsupported(&'static str),
	Value(&'static str),
	RegisterMismatch,
	ConfigurationChanged,
	Rejected,
}

// ---------------------------------------------------------------- fingerprint

/// `quest_sys::NumericalFingerprint`, cut down.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Fingerprint {
	pub round_to_nearest: bool,
	pub flush_to_zero: bool,
	pub validation_epsilon: f64,
}
impl Fingerprint {
	pub const GOOD: Self = Self {
		round_to_nearest: true,
		flush_to_zero: false,
		validation_epsilon: 1e-12,
	};
}
thread_local! {
	static NATIVE_FINGERPRINT: Cell<Fingerprint> = const { Cell::new(Fingerprint::GOOD) };
	static NATIVE_READS: Cell<usize> = const { Cell::new(0) };
	/// Every native call a scenario makes, in order, so "admission before mutation" is visible.
	pub static NATIVE_LOG: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}
/// `quest_sys::get_numerical_fingerprint()`: the one impure input.
pub fn read_native_fingerprint() -> Result<Fingerprint> {
	NATIVE_READS.with(|n| n.set(n.get() + 1));
	Ok(NATIVE_FINGERPRINT.with(Cell::get))
}
pub fn set_native_fingerprint(fingerprint: Fingerprint) {
	NATIVE_FINGERPRINT.with(|f| f.set(fingerprint));
}
pub fn native_fingerprint_reads() -> usize {
	NATIVE_READS.with(Cell::get)
}
pub fn native(call: impl Into<String>) {
	NATIVE_LOG.with(|log| log.borrow_mut().push(call.into()));
}
pub fn take_native_log() -> Vec<String> {
	NATIVE_LOG.with(|log| std::mem::take(&mut *log.borrow_mut()))
}

// ---------------------------------------------------------------- plan IR

struct MatrixData {
	dimension: usize,
	diagonal: bool,
	unitary_residual: Option<f64>,
}
/// `quest_compile::NumericalOperator`: `Arc`-backed, so clones share storage and identity.
#[derive(Clone)]
pub struct NumericalOperator(Arc<MatrixData>);
impl NumericalOperator {
	pub fn dense(num_qubits: u32) -> Self {
		Self(Arc::new(MatrixData {
			dimension: 1 << num_qubits,
			diagonal: false,
			unitary_residual: None,
		}))
	}
	pub fn diagonal(num_qubits: u32) -> Self {
		Self(Arc::new(MatrixData {
			dimension: 1 << num_qubits,
			diagonal: true,
			unitary_residual: None,
		}))
	}
	pub fn unitary(num_qubits: u32, residual: f64) -> Self {
		Self(Arc::new(MatrixData {
			dimension: 1 << num_qubits,
			diagonal: false,
			unitary_residual: Some(residual),
		}))
	}
	pub fn storage_identity(&self) -> usize {
		Arc::as_ptr(&self.0).addr()
	}
	pub fn dimension(&self) -> usize {
		self.0.dimension
	}
	pub fn is_diagonal(&self) -> bool {
		self.0.diagonal
	}
	pub fn unitary_residual(&self) -> Option<f64> {
		self.0.unitary_residual
	}
	/// Bytes the source retains (the plan already owns these; the ledger charges its copy).
	pub fn bytes(&self) -> usize {
		self.dimension() * self.dimension() * 16
	}
}
/// `Arc<[NumericalOperator]>`, as in `QuantumPayload::Channel` and `Operation::Channel`.
pub type Kraus = Arc<[NumericalOperator]>;

/// `quest_compile::OracleFragment`: a shared body; identity is `Arc::ptr_eq` on the body.
#[derive(Clone)]
pub struct OracleFragment {
	body: Arc<Vec<Operation>>,
	pub adjoint: bool,
	pub num_qubits: usize,
}
impl OracleFragment {
	pub fn new(num_qubits: usize, body: Vec<Operation>) -> Self {
		Self {
			body: Arc::new(body),
			adjoint: false,
			num_qubits,
		}
	}
	pub fn adjoint(&self) -> Self {
		Self {
			adjoint: !self.adjoint,
			..self.clone()
		}
	}
	pub fn operations(&self) -> &[Operation] {
		&self.body
	}
	pub fn shares_storage_with(&self, other: &Self) -> bool {
		Arc::ptr_eq(&self.body, &other.body)
	}
}

#[derive(Clone)]
pub enum Operation {
	Gate {
		targets: Vec<usize>,
		controls: Vec<(usize, bool)>,
	},
	Numerical {
		matrix: NumericalOperator,
		targets: Vec<usize>,
		controls: Vec<(usize, bool)>,
	},
	Channel {
		kraus: Kraus,
		targets: Vec<usize>,
	},
	Reset {
		qubit: usize,
	},
	Measure {
		qubit: usize,
		bit: usize,
	},
	Oracle {
		fragment: OracleFragment,
		targets: Vec<usize>,
		controls: Vec<(usize, bool)>,
	},
	Conditional {
		bit: usize,
		expected: bool,
		operation: Box<Operation>,
	},
}
pub fn profile(controls: &[(usize, bool)]) -> Vec<bool> {
	controls.iter().map(|&(_, positive)| positive).collect()
}

/// `quest_compile::RegionPlan`.
pub struct RegionPlan {
	pub num_qubits: usize,
	pub num_bits: usize,
	pub instructions: Vec<Operation>,
	pub provenance_bytes: usize,
}

/// `quest_language::QuantumPayload`.
#[derive(Clone)]
pub enum QuantumPayload {
	Matrix {
		matrix: NumericalOperator,
		control_states: Arc<[bool]>,
	},
	Channel {
		kraus: Kraus,
	},
}
/// A static built-in dispatch record (`vm::GateRequest`).
#[derive(Clone)]
pub struct GateRequest {
	pub targets: Vec<usize>,
	pub controls: Vec<(usize, bool)>,
}
/// `quest_compile::Program<Executable>`: structured SSA, cut to what preparation reads.
pub struct Program {
	pub num_qubits: usize,
	pub ir_bytes: usize,
	pub source_bytes: usize,
	pub payloads: BTreeMap<usize, QuantumPayload>,
	/// Capture id → fragment. Some captures are unreachable and get no native resources.
	pub oracle_captures: BTreeMap<usize, OracleFragment>,
	pub reachable_captures: Vec<usize>,
	pub static_gates: BTreeMap<usize, GateRequest>,
	pub has_reset: bool,
}

// ---------------------------------------------------------------- environment

/// `quest::environment::RuntimeResources`.
pub struct RuntimeResources {
	pub name: &'static str,
	budget: usize,
	allocated: Cell<usize>,
	pub gpu: bool,
	_thread: PhantomData<std::rc::Rc<()>>,
}
impl RuntimeResources {
	pub fn new(name: &'static str, budget: usize) -> Self {
		Self {
			name,
			budget,
			allocated: Cell::new(0),
			gpu: false,
			_thread: PhantomData,
		}
	}
	pub fn allocated_bytes(&self) -> usize {
		self.allocated.get()
	}
	pub fn available(&self) -> usize {
		self.budget.saturating_sub(self.allocated.get())
	}
	pub fn reserve(&self, bytes: usize) -> Result<Reservation<'_>> {
		let available = self.available();
		if bytes > available {
			return Err(Error::Budget {
				requested: bytes,
				available,
			});
		}
		self.allocated.set(self.allocated.get() + bytes);
		Ok(Reservation {
			environment: self,
			bytes,
		})
	}
	pub fn state_vector(&self, width: usize) -> Result<Register<'_, StateVector>> {
		native(format!("createQureg({width})"));
		Ok(Register::new(self, width))
	}
	pub fn density_matrix(&self, width: usize) -> Result<Register<'_, DensityMatrix>> {
		native(format!("createDensityQureg({width})"));
		Ok(Register::new(self, width))
	}
}
/// `quest::Environment`.
pub struct Environment {
	pub resources: RuntimeResources,
}

/// `quest::environment::Reservation`, with `resize` already renamed to the shrink-only `shrink_to`.
pub struct Reservation<'a> {
	pub environment: &'a RuntimeResources,
	bytes: usize,
}
impl Reservation<'_> {
	pub fn bytes(&self) -> usize {
		self.bytes
	}
	/// Shrink-only: a measured entry never grows past the bound it was charged at.
	pub fn shrink_to(&mut self, bytes: usize) -> Result<()> {
		if bytes > self.bytes {
			return Err(Error::Value("measured entry grew past its reserved upper bound"));
		}
		self.environment
			.allocated
			.set(self.environment.allocated.get() - (self.bytes - bytes));
		self.bytes = bytes;
		Ok(())
	}
}
impl Drop for Reservation<'_> {
	fn drop(&mut self) {
		self.environment
			.allocated
			.set(self.environment.allocated.get() - self.bytes);
	}
}

// ---------------------------------------------------------------- registers

pub trait RegisterKind {
	const DENSITY: bool;
}
pub struct StateVector;
pub struct DensityMatrix;
impl RegisterKind for StateVector {
	const DENSITY: bool = false;
}
impl RegisterKind for DensityMatrix {
	const DENSITY: bool = true;
}
/// `quest::Register<'env, K>`.
pub struct Register<'env, K: RegisterKind> {
	resources: &'env RuntimeResources,
	width: usize,
	pub writes: usize,
	_kind: PhantomData<K>,
}
impl<'env, K: RegisterKind> Register<'env, K> {
	fn new(resources: &'env RuntimeResources, width: usize) -> Self {
		Self {
			resources,
			width,
			writes: 0,
			_kind: PhantomData,
		}
	}
	pub fn resources(&self) -> &'env RuntimeResources {
		self.resources
	}
	pub fn num_qubits(&self) -> usize {
		self.width
	}
	pub fn is_density(&self) -> bool {
		K::DENSITY
	}
	pub fn init_zero(&mut self) {
		native("initZeroState");
	}
	/// Any native mutation.
	pub fn apply(&mut self, what: &str) {
		self.writes += 1;
		native(what.to_string());
	}
}
/// `quest::collective::CollectiveRegister`: a distributed state vector.
pub struct CollectiveRegister<'env> {
	pub inner: Register<'env, StateVector>,
	pub id: u64,
}

// ---------------------------------------------------------------- native handles

/// A materialized native handle and the bytes QuEST's layout gives it:
/// forward plus adjoint, plus the GPU copy.
#[derive(Debug)]
pub struct NativeHandle {
	pub kind: &'static str,
	pub layout_bytes: usize,
}
pub fn native_matrix(matrix: &NumericalOperator, profile: &[bool], gpu: bool) -> Result<NativeHandle> {
	let dimension = matrix
		.dimension()
		.checked_shl(u32::try_from(profile.len()).map_err(|_| Error::Overflow)?)
		.ok_or(Error::Overflow)?;
	let elements = if matrix.is_diagonal() {
		dimension
	} else {
		dimension * dimension
	};
	native(format!("createCompMatr x2 ({elements} elements)"));
	Ok(NativeHandle {
		kind: "matrix variant",
		layout_bytes: elements * 16 * 2 * if gpu { 2 } else { 1 },
	})
}
pub fn native_kraus(kraus: &Kraus, gpu: bool) -> Result<NativeHandle> {
	let dimension = kraus.first().ok_or(Error::Value("empty Kraus channel"))?.dimension();
	native(format!("createKrausMap({} ops)", kraus.len()));
	let square = dimension * dimension;
	Ok(NativeHandle {
		kind: "Kraus channel",
		layout_bytes: square * square * 16 * if gpu { 2 } else { 1 } + square * kraus.len() * 16,
	})
}
pub fn native_reset_map(gpu: bool) -> Result<NativeHandle> {
	native("createKrausMap(reset)");
	Ok(NativeHandle {
		kind: "reset map",
		layout_bytes: 16 * 16 * if gpu { 2 } else { 1 } + 4 * 2 * 16,
	})
}

/// `NativeControls`: Rust scratch for one dispatch, sized at preparation.
pub struct NativeControls {
	pub wires: Vec<i32>,
	pub states: Vec<i32>,
}
impl NativeControls {
	pub fn with_capacity(count: usize) -> Result<Self> {
		Ok(Self {
			wires: Vec::with_capacity(count),
			states: Vec::with_capacity(count),
		})
	}
	pub fn retained_bytes(&self) -> usize {
		(self.wires.capacity() + self.states.capacity()) * size_of::<i32>()
	}
}
