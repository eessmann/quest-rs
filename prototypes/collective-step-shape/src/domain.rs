//! PROTOTYPE stubs: just enough of quest's types, with the real names, for the
//! rewritten call sites to read like the real ones. Bodies are fake.
use crate::protocol::{Rejection, Sequence};
use crate::sim::Comm;
use std::cell::{Cell, RefCell};
use std::fmt;

// ---------------------------------------------------------------- scenario knobs
/// Per-rank stand-ins for real inputs that differ on one rank.
#[derive(Clone, Default)]
pub struct Faults {
	pub budget: Option<usize>,
	pub payload_differs: bool,
	pub native_fails: bool,
	pub peak: Option<usize>,
	pub fail_between_phases: bool,
	pub forget_session: bool,
}
thread_local! { static FAULTS: RefCell<Faults> = RefCell::new(Faults::default()); }
pub fn set_faults(faults: Faults) {
	FAULTS.with(|c| *c.borrow_mut() = faults);
}
#[must_use]
pub fn faults() -> Faults {
	FAULTS.with(|c| c.borrow().clone())
}
/// SCENARIO HOOK: a local failure on one rank after the first agreement (issue #2).
///
/// # Errors
/// When the scenario injects it.
pub fn fault_between_phases() -> Result<()> {
	if faults().fail_between_phases {
		Err(Error::Value("injected local failure between phases"))
	} else {
		Ok(())
	}
}

// ---------------------------------------------------------------- quest::Error
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
	Value(&'static str),
	Overflow,
	Budget {
		requested: usize,
		available: usize,
	},
	Backend(&'static str),
	/// New: what a peer of a failing rank returns.
	Rejected(Rejection),
}
impl fmt::Display for Error {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			Self::Value(v) => write!(f, "invalid value: {v}"),
			Self::Overflow => write!(f, "overflow"),
			Self::Budget {
				requested,
				available,
			} => write!(
				f,
				"memory budget exceeded: requested {requested}, available {available}"
			),
			Self::Backend(op) => write!(f, "QuEST failed: {op}"),
			Self::Rejected(r) => write!(f, "{r}"),
		}
	}
}
impl From<Rejection> for Error {
	fn from(r: Rejection) -> Self {
		Self::Rejected(r)
	}
}
pub type Result<T> = std::result::Result<T, Error>;

/// quest::qsvt::Error: a rejection maps through its `Runtime` variant.
pub mod qsvt {
	use super::Rejection;
	use std::fmt;
	#[derive(Debug, Clone, PartialEq, Eq)]
	pub enum Error {
		Runtime(super::Error),
		Model(&'static str),
	}
	impl From<super::Error> for Error {
		fn from(e: super::Error) -> Self {
			Self::Runtime(e)
		}
	}
	impl From<Rejection> for Error {
		fn from(r: Rejection) -> Self {
			Self::Runtime(super::Error::Rejected(r))
		}
	}
	impl fmt::Display for Error {
		fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
			match self {
				Self::Runtime(e) => write!(f, "{e}"),
				Self::Model(m) => write!(f, "QSVT model: {m}"),
			}
		}
	}
	pub type Result<T> = std::result::Result<T, Error>;
}

/// # Errors
/// On overflow.
pub fn add(a: usize, b: usize) -> Result<usize> {
	a.checked_add(b).ok_or(Error::Overflow)
}
/// # Errors
/// On overflow.
pub fn mul(a: usize, b: usize) -> Result<usize> {
	a.checked_mul(b).ok_or(Error::Overflow)
}

// ---------------------------------------------------------------- resources
#[derive(Clone, Copy)]
pub struct MemoryBudget(usize);
impl MemoryBudget {
	#[must_use]
	pub const fn new(bytes: usize) -> Self {
		Self(bytes)
	}
	#[must_use]
	pub const fn bytes(self) -> usize {
		self.0
	}
}

pub struct RuntimeResources {
	budget: usize,
	allocated: Cell<usize>,
}
impl RuntimeResources {
	#[must_use]
	pub const fn new(budget: usize) -> Self {
		Self {
			budget,
			allocated: Cell::new(0),
		}
	}
	/// # Errors
	/// Over budget.
	pub fn reserve(&self, bytes: usize) -> Result<Reservation<'_>> {
		let available = self.budget - self.allocated.get();
		if bytes > available {
			return Err(Error::Budget {
				requested: bytes,
				available,
			});
		}
		self.allocated.set(self.allocated.get() + bytes);
		Ok(Reservation {
			resources: self,
			bytes,
		})
	}
	#[must_use]
	pub const fn memory_budget(&self) -> MemoryBudget {
		MemoryBudget(self.budget)
	}
	#[must_use]
	pub fn allocated_bytes(&self) -> usize {
		self.allocated.get()
	}
	/// # Errors
	/// Over budget.
	pub fn admit_plan(&self, plan: Plan) -> Result<PlanAdmission<'_>> {
		Ok(PlanAdmission {
			storage: self.reserve(plan.native_bytes)?,
		})
	}
}

pub struct Reservation<'a> {
	resources: &'a RuntimeResources,
	bytes: usize,
}
impl Reservation<'_> {
	#[must_use]
	pub const fn bytes(&self) -> usize {
		self.bytes
	}
	/// # Errors
	/// Over budget.
	pub fn resize(&mut self, bytes: usize) -> Result<()> {
		if bytes > self.bytes {
			std::mem::forget(self.resources.reserve(bytes - self.bytes)?);
		} else {
			self.resources
				.allocated
				.set(self.resources.allocated.get() - (self.bytes - bytes));
		}
		self.bytes = bytes;
		Ok(())
	}
}
impl Drop for Reservation<'_> {
	fn drop(&mut self) {
		self.resources
			.allocated
			.set(self.resources.allocated.get() - self.bytes);
	}
}

// ---------------------------------------------------------------- environment and registers
pub struct CollectiveEnvironment<'c> {
	pub comm: &'c Comm,
	pub resources: RuntimeResources,
}
impl<'c> CollectiveEnvironment<'c> {
	#[must_use]
	pub const fn new(comm: &'c Comm, budget: usize) -> Self {
		Self {
			comm,
			resources: RuntimeResources::new(budget),
		}
	}
	/// Fallible like the real one (owner-thread check). Issue #2's `self.size()?` lives here.
	///
	/// # Errors
	/// Never, in the sketch.
	pub fn size(&self) -> Result<i32> {
		i32::try_from(self.comm.ranks()).map_err(|_| Error::Overflow)
	}
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QubitCount(pub usize);
impl QubitCount {
	#[must_use]
	pub const fn get(self) -> usize {
		self.0
	}
	#[must_use]
	pub const fn dimension(self) -> usize {
		1 << self.0
	}
}

pub struct Register<'env> {
	_storage: Reservation<'env>,
	count: QubitCount,
}
impl<'env> Register<'env> {
	/// # Errors
	/// Over budget.
	pub fn admit_allocation(
		resources: &'env RuntimeResources,
		count: QubitCount,
	) -> Result<Reservation<'env>> {
		resources.reserve(mul(count.dimension(), 16)?)
	}
	/// Native: a QuEST collective.
	///
	/// # Errors
	/// When the scenario makes QuEST fail.
	pub fn allocate_admitted(
		admission: Reservation<'env>,
		count: QubitCount,
		comm: &Comm,
	) -> Result<Self> {
		comm.native_collective("createQureg");
		if faults().native_fails {
			return Err(Error::Backend("createQureg"));
		}
		Ok(Self {
			_storage: admission,
			count,
		})
	}
	/// # Errors
	/// Out of range.
	pub fn check_qubit(&self, qubit: usize) -> Result<i32> {
		if qubit < self.count.get() {
			i32::try_from(qubit).map_err(|_| Error::Overflow)
		} else {
			Err(Error::Value("qubit index"))
		}
	}
	pub const fn pin(&mut self) -> &mut Self {
		self
	}
}
/// Native: a QuEST collective.
///
/// # Errors
/// Never, in the sketch.
pub fn apply_qubit_projector(
	_: &mut Register<'_>,
	_qubit: i32,
	_outcome: i32,
	comm: &Comm,
) -> Result<()> {
	comm.native_collective("applyQubitProjector");
	Ok(())
}

pub struct CollectiveRegister<'env, 'c> {
	pub inner: Register<'env>,
	pub environment: &'env CollectiveEnvironment<'c>,
	pub id: Sequence,
}

// ---------------------------------------------------------------- prepare
pub struct Program {
	pub ir_bytes: usize,
	pub source_bytes: usize,
}
#[derive(Clone, Copy)]
pub struct ProgramResources {
	pub ir_bytes: usize,
	pub source_bytes: usize,
}
impl Program {
	#[must_use]
	pub const fn resources(&self) -> ProgramResources {
		ProgramResources {
			ir_bytes: self.ir_bytes,
			source_bytes: self.source_bytes,
		}
	}
	#[must_use]
	pub const fn ssa(&self) -> &Self {
		self
	}
	/// # Errors
	/// Never, in the sketch.
	pub const fn try_coherent_region_with_limits(
		&self,
		_: InterpreterLimits,
		_: ProgramLimits,
		slice: usize,
	) -> Result<Region> {
		Ok(Region { bytes: slice / 8 })
	}
}
#[derive(Clone, Copy)]
pub struct InterpreterLimits {
	pub storage_bytes: usize,
}
impl Default for InterpreterLimits {
	fn default() -> Self {
		Self {
			storage_bytes: 1 << 20,
		}
	}
}
#[derive(Clone, Copy, Default)]
pub struct ProgramLimits;
pub struct Region {
	bytes: usize,
}
impl Region {
	/// # Errors
	/// Never, in the sketch.
	pub const fn plan(self) -> Result<Plan> {
		Ok(Plan {
			native_bytes: self.bytes,
		})
	}
}
pub struct Plan {
	native_bytes: usize,
}
pub struct PlanAdmission<'e> {
	storage: Reservation<'e>,
}
impl<'e> PlanAdmission<'e> {
	/// Native: a QuEST collective.
	///
	/// # Errors
	/// When the scenario makes QuEST fail.
	pub fn materialize(self, comm: &Comm) -> Result<PreparedRegion<'e>> {
		comm.native_collective("prepare native caches");
		if faults().native_fails {
			return Err(Error::Backend("prepare native caches"));
		}
		Ok(PreparedRegion {
			_storage: self.storage,
		})
	}
}
pub struct PreparedRegion<'e> {
	_storage: Reservation<'e>,
}
#[derive(Clone, Debug, Default)]
pub struct RunOutput {
	pub bits: Vec<bool>,
}
pub mod output_storage {
	use super::{Program, Result, RunOutput};
	/// # Errors
	/// Never, in the sketch.
	pub const fn estimated_bytes(_: &Program) -> Result<usize> {
		Ok(64)
	}
	/// # Errors
	/// Never, in the sketch.
	pub fn encode(_: &RunOutput, _slice: usize) -> Result<Vec<u8>> {
		Ok(vec![0; 16])
	}
}
pub mod collective_admission {
	use super::{Error, Plan, Result};
	/// # Errors
	/// Rank count not a power of two.
	pub const fn admit(_: &Plan, ranks: usize, _slice: usize) -> Result<()> {
		if ranks.is_power_of_two() {
			Ok(())
		} else {
			Err(Error::Value("ranks"))
		}
	}
}
pub mod collective_payload {
	use super::{Plan, Result, faults};
	/// # Errors
	/// Never, in the sketch.
	pub fn encode(plan: &Plan, _slice: usize) -> Result<Vec<u8>> {
		let mut bytes = plan.native_bytes.to_le_bytes().to_vec();
		if faults().payload_differs {
			bytes.push(1);
		}
		Ok(bytes)
	}
}
/// # Errors
/// Never, in the sketch.
pub fn coherent_output(_: &Program, _: InterpreterLimits) -> Result<RunOutput> {
	Ok(RunOutput::default())
}
pub struct CollectivePreparedProgram<'env, 'c> {
	pub inner: PreparedRegion<'env>,
	pub program: Program,
	pub output: RunOutput,
	pub output_bytes: usize,
	pub program_storage: Reservation<'env>,
	pub environment: &'env CollectiveEnvironment<'c>,
	pub id: Sequence,
}

// ---------------------------------------------------------------- matching LCU
#[derive(Clone, Copy, Debug)]
pub struct Complex64 {
	pub re: f64,
	pub im: f64,
}
#[derive(Clone, Copy)]
pub struct MatchingHeader {
	pub rows: usize,
	pub record_digest: u64,
}
/// Stand-in for `matching::collective::PreparedMatching`, created by an earlier step.
pub struct Child<'env, 'c> {
	pub environment: &'env CollectiveEnvironment<'c>,
	pub count: QubitCount,
	pub targets: Vec<usize>,
	pub header: MatchingHeader,
	pub id: Sequence,
}
impl<'c> Child<'_, 'c> {
	#[must_use]
	pub const fn num_qubits(&self) -> QubitCount {
		self.count
	}
	#[must_use]
	pub fn targets(&self) -> &[usize] {
		&self.targets
	}
	#[must_use]
	pub const fn header(&self) -> MatchingHeader {
		self.header
	}
	#[must_use]
	pub const fn environment(&self) -> &CollectiveEnvironment<'c> {
		self.environment
	}
	#[must_use]
	pub const fn id(&self) -> Sequence {
		self.id
	}
}
#[derive(Clone, Copy)]
pub struct PlanLimits {
	pub max_terms: usize,
	pub max_bytes: usize,
	pub max_compile_work: usize,
}
#[derive(Clone, Copy)]
pub struct MatchingLcuLimits {
	pub plan: PlanLimits,
	pub max_constructor_work: usize,
	pub node_budget: MemoryBudget,
	pub ranks_per_node: usize,
}
impl Default for MatchingLcuLimits {
	fn default() -> Self {
		Self {
			plan: PlanLimits {
				max_terms: 64,
				max_bytes: 4096,
				max_compile_work: 1 << 20,
			},
			max_constructor_work: 1 << 20,
			node_budget: MemoryBudget::new(64 << 20),
			ranks_per_node: 2,
		}
	}
}
pub const STACK_ALLOWANCE: usize = 4096;
/// # Errors
/// Selector width does not fit.
pub fn selector_shape(count: QubitCount, width: usize, selectors: usize) -> Result<()> {
	if add(width, selectors)? <= count.get() {
		Ok(())
	} else {
		Err(Error::Value("weighted matching selector width"))
	}
}
/// # Errors
/// On overflow.
pub fn constructor_metadata_work(
	terms: usize,
	width: usize,
	parts: usize,
	_: MatchingLcuLimits,
) -> Result<usize> {
	mul(mul(terms, width)?, parts)
}
/// # Errors
/// On overflow.
#[allow(
	clippy::ptr_arg,
	reason = "mirrors the real signature, which reads capacities"
)]
pub fn input_bytes<T>(
	terms: &Vec<(Complex64, T)>,
	selectors: &Vec<usize>,
	width: usize,
	owner: usize,
) -> Result<usize> {
	add(
		add(mul(terms.capacity(), 64)?, mul(selectors.capacity(), 8)?)?,
		add(mul(width, 8)?, owner)?,
	)
}
/// This rank's managed peak. The scenario can make one rank's peak large.
///
/// # Errors
/// Never, in the sketch.
pub fn checked_peak(
	resources: &RuntimeResources,
	_: MatchingLcuLimits,
	_parts: usize,
) -> Result<usize> {
	Ok(faults().peak.unwrap_or_else(|| resources.allocated_bytes()))
}
/// The second half of today's `node_peak`, now applied to the agreed maximum.
///
/// # Errors
/// Node budget exceeded.
pub fn node_admission(max_rank_peak: usize, limits: MatchingLcuLimits) -> Result<()> {
	let node = mul(max_rank_peak, limits.ranks_per_node)?;
	if node > limits.node_budget.bytes() {
		return Err(Error::Budget {
			requested: node,
			available: limits.node_budget.bytes(),
		});
	}
	Ok(())
}
/// The bytes today's `equal(&payload)` broadcasts; now only digested.
///
/// # Errors
/// On overflow.
pub fn frame(
	terms: &[(Complex64, Child<'_, '_>)],
	selectors: &[usize],
	_: MatchingLcuLimits,
) -> qsvt::Result<Vec<u8>> {
	let mut out = Vec::with_capacity(add(mul(terms.len(), 1024)?, mul(selectors.len(), 8)?)?);
	for (weight, child) in terms {
		out.extend_from_slice(&weight.re.to_bits().to_le_bytes());
		out.extend_from_slice(&weight.im.to_bits().to_le_bytes());
		out.extend_from_slice(&child.header.record_digest.to_le_bytes());
	}
	for &s in selectors {
		out.extend_from_slice(&(s as u64).to_le_bytes());
	}
	if faults().payload_differs {
		out.push(1);
	}
	Ok(out)
}
/// # Errors
/// Overlapping or out-of-range targets.
pub fn mapping(child: &[usize], selectors: &[usize], count: QubitCount) -> Result<Vec<usize>> {
	let mut out = Vec::with_capacity(add(child.len(), selectors.len())?);
	out.extend_from_slice(child);
	out.extend_from_slice(selectors);
	let mut mask = 0usize;
	for &target in &out {
		let bit = 1usize << target;
		if target >= count.get() || mask & bit != 0 {
			return Err(Error::Value("weighted matching target overlap/width"));
		}
		mask |= bit;
	}
	Ok(out)
}
pub struct EncodingDescriptor {
	pub rows: usize,
}
impl EncodingDescriptor {
	/// # Errors
	/// Never, in the sketch.
	pub const fn from_matching_header(h: MatchingHeader) -> Result<Self> {
		Ok(Self { rows: h.rows })
	}
}
pub struct LcuPlanResources {
	pub compile_work: usize,
}
pub struct LcuPlan {
	selectors: usize,
	compile_work: usize,
	steps: Vec<u64>,
}
impl LcuPlan {
	/// # Errors
	/// Empty, or over its compile-work limit.
	pub fn new(
		descriptors: Vec<(Complex64, EncodingDescriptor)>,
		limits: PlanLimits,
	) -> qsvt::Result<Self> {
		if descriptors.is_empty() {
			return Err(qsvt::Error::Model("empty LCU"));
		}
		let compile_work = mul(descriptors.len(), 10)?;
		if compile_work > limits.max_compile_work {
			return Err(qsvt::Error::Model("compile work"));
		}
		Ok(Self {
			selectors: descriptors.len().next_power_of_two().trailing_zeros() as usize,
			compile_work,
			steps: descriptors
				.iter()
				.flat_map(|(w, d)| [w.re.to_bits(), d.rows as u64])
				.collect(),
		})
	}
	#[must_use]
	pub const fn selector_qubits(&self) -> usize {
		self.selectors
	}
	#[must_use]
	pub const fn resources(&self) -> LcuPlanResources {
		LcuPlanResources {
			compile_work: self.compile_work,
		}
	}
	/// # Errors
	/// On overflow.
	pub fn retained_bytes(&self) -> Result<usize> {
		add(64, mul(self.steps.len(), 8)?)
	}
	/// Today `compiled_equal` sends each of these events through `equal`, about eight
	/// rounds per event in each direction; here they are only digested.
	///
	/// # Errors
	/// On overflow.
	pub fn compiled_stream(&self, targets: &[usize]) -> Result<Vec<u8>> {
		let mut out = Vec::with_capacity(mul(add(self.steps.len(), targets.len())?, 8)?);
		for w in self
			.steps
			.iter()
			.copied()
			.chain(targets.iter().map(|&t| t as u64))
		{
			out.extend_from_slice(&w.to_le_bytes());
		}
		Ok(out)
	}
}
pub struct ReplayGateExecutor<'env> {
	_storage: Reservation<'env>,
}
impl<'env> ReplayGateExecutor<'env> {
	/// # Errors
	/// Over budget.
	pub fn with_resources(resources: &'env RuntimeResources, count: QubitCount) -> Result<Self> {
		Ok(Self {
			_storage: resources.reserve(mul(count.get(), 32)?)?,
		})
	}
}
pub struct PreparedMatchingLcu<'env, 'c> {
	pub environment: &'env CollectiveEnvironment<'c>,
	pub terms: Vec<(Complex64, Child<'env, 'c>)>,
	pub plan: LcuPlan,
	pub targets: Vec<usize>,
	pub count: QubitCount,
	pub executor: ReplayGateExecutor<'env>,
	pub metadata: Reservation<'env>,
	pub plan_storage: Reservation<'env>,
	pub limits: MatchingLcuLimits,
	pub id: Sequence,
	pub constructor_work: usize,
}
