//! Pure payload and dispatch inventory walking under checked limits.
mod calls;
use super::{ForecastOperation, GateRecipe, MatrixRecipe, MatrixTable};
use crate::{
	BudgetCategory, BudgetLease, BudgetLedger, Control, ControlState, Error, GateAction, Operation,
	RegionPlan, Result,
};

/// Finite ceilings applied before recursively expanding oracle work or publishing payloads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecipeLimits {
	pub(super) work: usize,
	pub(super) profiles: usize,
	pub(super) storage_bytes: usize,
}
impl Default for RecipeLimits {
	fn default() -> Self {
		Self {
			work: 10_000_000,
			profiles: 1_000_000,
			storage_bytes: 256 * 1024 * 1024,
		}
	}
}
impl RecipeLimits {
	/// # Errors
	/// Rejects ceilings above the shared task-wide hard bounds.
	pub fn new(work: usize, profiles: usize, storage_bytes: usize) -> Result<Self> {
		let default = Self::default();
		if work > default.work
			|| profiles > default.profiles
			|| storage_bytes > default.storage_bytes
		{
			return Err(Error::Budget("dispatch recipe limits"));
		}
		Ok(Self {
			work,
			profiles,
			storage_bytes,
		})
	}
	#[must_use]
	pub const fn with_storage_cap(mut self, bytes: usize) -> Self {
		if bytes < self.storage_bytes {
			self.storage_bytes = bytes;
		}
		self
	}
	#[must_use]
	pub const fn work(self) -> usize {
		self.work
	}
	#[must_use]
	pub const fn profiles(self) -> usize {
		self.profiles
	}
	#[must_use]
	pub const fn storage_bytes(self) -> usize {
		self.storage_bytes
	}
}

/// Pure payload and dispatch inventory. Signed matrix descriptors may share a native pair.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PreparedRecipeInventory {
	density: bool,
	unique_matrices: usize,
	native_variants: usize,
	payload_bytes: usize,
	native_apply_calls: usize,
	native_dispatches: usize,
	logical_state_passes: usize,
	arithmetic: u64,
	work: usize,
	retained_bytes: usize,
}
impl PreparedRecipeInventory {
	/// Analyze a coherent executable, expanding nested oracle occurrences.
	/// # Errors
	/// Rejects dynamic effects, excessive nesting and checked arithmetic overflow.
	pub fn from_plan(plan: &RegionPlan, density: bool) -> Result<Self> {
		Self::from_plan_with_limits(plan, density, RecipeLimits::default())
	}
	/// Analyze under caller-reserved ceilings from the shared optimization ledger.
	/// # Errors
	/// Rejects exhausted work, profile or retained storage allowance.
	pub fn from_plan_with_limits(
		plan: &RegionPlan,
		density: bool,
		limits: RecipeLimits,
	) -> Result<Self> {
		Self::from_operations(
			plan.num_qubits(),
			plan.instructions()
				.iter()
				.map(crate::Instruction::operation),
			density,
			limits,
			None,
		)
	}

	pub(crate) fn from_operations<'a>(
		width: usize,
		operations: impl Iterator<Item = impl Into<ForecastOperation<'a>>>,
		density: bool,
		limits: RecipeLimits,
		ledger: Option<&BudgetLedger>,
	) -> Result<Self> {
		let mut walk = InventoryWalker {
			calls: calls::Pending::default(),
			profiles: MatrixTable::new(),
			pairs: MatrixTable::new(),
			result: Self {
				density,
				unique_matrices: 0,
				native_variants: 0,
				payload_bytes: 0,
				native_apply_calls: 0,
				native_dispatches: 0,
				logical_state_passes: 0,
				arithmetic: 0,
				work: 0,
				retained_bytes: 0,
			},
			density,
			width,
			limits,
			meter: ledger
				.map(|ledger| {
					ledger
						.reserve(BudgetCategory::Verification, 0, 0)
						.map(|storage| (ledger, storage))
				})
				.transpose()?,
			work: 0,
			storage_bytes: 0,
		};
		for operation in operations {
			match operation.into() {
				ForecastOperation::Operation(op) => walk.operation(op, &[], 0, 0)?,
				ForecastOperation::Call(call) => walk.root(call.symbolic())?,
			}
		}
		walk.drain_calls()?;
		walk.result.work = walk.work;
		walk.result.retained_bytes = walk.storage_bytes;
		Ok(walk.result)
	}
	/// Distinct signed matrix descriptors, including profiles sharing one pair.
	#[must_use]
	pub const fn unique_matrices(self) -> usize {
		self.unique_matrices
	}
	#[must_use]
	pub const fn density(self) -> bool {
		self.density
	}
	/// Native handles, counting both directions once per physical pair.
	#[must_use]
	pub const fn native_variants(self) -> usize {
		self.native_variants
	}
	#[must_use]
	pub const fn payload_bytes(self) -> usize {
		self.payload_bytes
	}
	#[must_use]
	pub const fn native_apply_calls(self) -> usize {
		self.native_apply_calls
	}
	#[must_use]
	pub const fn native_dispatches(self) -> usize {
		self.native_dispatches
	}
	#[must_use]
	pub const fn logical_state_passes(self) -> usize {
		self.logical_state_passes
	}
	/// Single-sided arithmetic work per state entry in the native forecast.
	#[must_use]
	pub const fn arithmetic(self) -> u64 {
		self.arithmetic
	}
	#[must_use]
	pub const fn work(self) -> usize {
		self.work
	}
	#[must_use]
	pub const fn retained_bytes(self) -> usize {
		self.retained_bytes
	}
}
struct InventoryWalker<'a> {
	calls: calls::Pending<'a>,
	meter: Option<(&'a BudgetLedger, BudgetLease)>,
	profiles: MatrixTable<()>,
	pairs: MatrixTable<()>,
	result: PreparedRecipeInventory,
	density: bool,
	width: usize,
	limits: RecipeLimits,
	work: usize,
	storage_bytes: usize,
}
impl InventoryWalker<'_> {
	fn operation(
		&mut self,
		op: &Operation,
		inherited: &[bool],
		depth: usize,
		scratch_live: usize,
	) -> Result<()> {
		self.charge_work(1)?;
		if depth > 64 {
			return Err(Error::Budget("oracle nesting"));
		}
		match op {
			Operation::Gate { gate, controls, .. } => {
				self.gate(GateAction::Gate(gate.clone()), controls, inherited)?;
			}
			Operation::GlobalPhase { controls, radians } => {
				self.gate(GateAction::GlobalPhase(*radians), controls, inherited)?;
			}
			Operation::Numerical {
				matrix, controls, ..
			} => {
				let profile_len = inherited
					.len()
					.checked_add(controls.len())
					.ok_or(Error::Budget("control profile"))?;
				self.charge_work(profile_len)?;
				let scratch = scratch_live
					.checked_add(
						profile_len
							.checked_mul(2)
							.ok_or(Error::Budget("dispatch recipe storage"))?,
					)
					.ok_or(Error::Budget("dispatch recipe storage"))?;
				let _scratch = self.scratch(scratch, scratch_live)?;
				let profile = extended_profile(inherited, controls, self.width)?;
				let recipe = MatrixRecipe::new(matrix, &profile)?;
				self.matrix(recipe, scratch, 1)?;
			}
			Operation::Oracle {
				fragment, controls, ..
			} => {
				let profile_len = inherited
					.len()
					.checked_add(controls.len())
					.ok_or(Error::Budget("control profile"))?;
				self.charge_work(profile_len)?;
				let next_scratch = scratch_live
					.checked_add(profile_len)
					.ok_or(Error::Budget("dispatch recipe storage"))?;
				let _scratch = self.scratch(next_scratch, scratch_live)?;
				let profile = extended_profile(inherited, controls, self.width)?;
				if profile
					.len()
					.checked_add(fragment.num_qubits())
					.ok_or(Error::Budget("oracle width"))?
					> self.width
				{
					return Err(Error::Budget("oracle width"));
				}
				for nested in fragment.operations() {
					self.operation(
						nested,
						&profile,
						depth
							.checked_add(1)
							.ok_or(Error::Budget("oracle nesting"))?,
						next_scratch,
					)?;
				}
			}
			Operation::Barrier { .. } => {}
			Operation::Conditional { .. }
			| Operation::Measure { .. }
			| Operation::Reset { .. }
			| Operation::Channel { .. } => {
				return Err(Error::Unsupported(
					"dynamic or stochastic dispatch inventory",
				));
			}
		}
		Ok(())
	}
	fn matrix(&mut self, recipe: MatrixRecipe<'_>, scratch: usize, uses: usize) -> Result<()> {
		let calls = times(recipe.native_apply_calls(self.density), uses)?;
		self.result.native_apply_calls = self
			.result
			.native_apply_calls
			.checked_add(calls)
			.ok_or(Error::Budget("dispatch count overflow"))?;
		self.add_dispatches(calls)?;
		self.add_passes(uses)?;
		let arithmetic = if recipe.is_diagonal() {
			1
		} else {
			u64::try_from(recipe.native_dimension())
				.map_err(|_| Error::Budget("matrix arithmetic"))?
		};
		self.add_arithmetic(units(arithmetic, uses)?)?;
		self.record_matrix(recipe, scratch)
	}
	fn record_matrix(&mut self, recipe: MatrixRecipe<'_>, scratch: usize) -> Result<()> {
		let next = self
			.profiles
			.len()
			.checked_add(1)
			.ok_or(Error::Budget("dispatch recipe profiles"))?;
		// Lookup and insertion in two trees of fixed-size keys, each bounded by
		// the number of distinct signed profiles.
		let comparisons = usize::try_from(next.ilog2())
			.ok()
			.and_then(|n| n.checked_add(2))
			.and_then(|n| n.checked_mul(4))
			.ok_or(Error::Budget("dispatch recipe work"))?;
		self.charge_work(comparisons)?;
		if self.profiles.contains_profile(recipe) {
			return Ok(());
		}
		if next > self.limits.profiles {
			return Err(Error::Budget("dispatch recipe profiles"));
		}
		let new_pair = !self.pairs.contains_pair(recipe);
		let payload = if new_pair { recipe.payload_bytes()? } else { 0 };
		// Include the first node and the amortized tree storage for each key.
		let key_bytes = MatrixTable::<()>::entry_bytes();
		let roots = if self.profiles.is_empty() { 2048 } else { 0 };
		let added = key_bytes
			.checked_add(roots)
			.and_then(|n| n.checked_add(if new_pair { key_bytes } else { 0 }))
			.ok_or(Error::StorageLimit)?;
		// Native handles exist only in the forecast. Compiler scratch consists
		// of the two lookup trees and the live inherited control profiles.
		if let Some((ledger, lease)) = &mut self.meter {
			ledger.extend(
				lease,
				u64::try_from(added).map_err(|_| Error::StorageLimit)?,
			)?;
		}
		self.storage_bytes = self
			.storage_bytes
			.checked_add(added)
			.and_then(|n| n.checked_add(if self.meter.is_some() { 0 } else { payload }))
			.ok_or(Error::StorageLimit)?;
		self.check_scratch(scratch)?;
		self.profiles.insert_profile(recipe, ())?;
		self.result.unique_matrices = next;
		if new_pair {
			self.pairs.insert_pair(recipe, ())?;
			self.result.native_variants = self
				.result
				.native_variants
				.checked_add(recipe.native_variant_count())
				.ok_or(Error::Budget("matrix count overflow"))?;
			self.result.payload_bytes = self
				.result
				.payload_bytes
				.checked_add(payload)
				.ok_or(Error::Budget("matrix payload overflow"))?;
		}
		Ok(())
	}
	fn gate(&mut self, action: GateAction, controls: &[Control], inherited: &[bool]) -> Result<()> {
		let count = inherited
			.len()
			.checked_add(controls.len())
			.ok_or(Error::Budget("dispatch recipe work"))?;
		self.charge_work(count)?;
		let zeros = inherited
			.iter()
			.filter(|&&state| !state)
			.count()
			.checked_add(
				controls
					.iter()
					.filter(|c| c.state() == ControlState::Zero)
					.count(),
			)
			.ok_or(Error::Budget("dispatch count overflow"))?;
		let recipe = GateRecipe::lower(action, zeros)?;
		self.gate_cost(&recipe, count != 0, 1)
	}
	fn gate_cost(&mut self, recipe: &GateRecipe, controlled: bool, uses: usize) -> Result<()> {
		self.charge_work(recipe.steps().len())?;
		self.add_arithmetic(units(recipe.arithmetic(self.density, controlled)?, uses)?)?;
		self.add_dispatches(times(recipe.native_calls(), uses)?)?;
		self.add_passes(times(
			recipe.logical_state_passes(self.density, controlled),
			uses,
		)?)
	}
	fn add_arithmetic(&mut self, amount: u64) -> Result<()> {
		self.result.arithmetic = self
			.result
			.arithmetic
			.checked_add(amount)
			.ok_or(Error::Budget("recipe arithmetic"))?;
		Ok(())
	}
	fn add_dispatches(&mut self, calls: usize) -> Result<()> {
		self.result.native_dispatches = self
			.result
			.native_dispatches
			.checked_add(calls)
			.ok_or(Error::Budget("dispatch count overflow"))?;
		Ok(())
	}
	fn add_passes(&mut self, passes: usize) -> Result<()> {
		self.result.logical_state_passes = self
			.result
			.logical_state_passes
			.checked_add(passes)
			.ok_or(Error::Budget("state pass count overflow"))?;
		Ok(())
	}
	fn scratch(&self, requested: usize, live: usize) -> Result<Option<BudgetLease>> {
		self.check_scratch(requested)?;
		self.meter
			.as_ref()
			.map(|(ledger, _)| {
				let bytes = requested.checked_sub(live).ok_or(Error::StorageLimit)?;
				ledger.reserve(
					BudgetCategory::Verification,
					0,
					u64::try_from(bytes).map_err(|_| Error::StorageLimit)?,
				)
			})
			.transpose()
	}
	fn charge_work(&mut self, count: usize) -> Result<()> {
		if let Some((ledger, _)) = self.meter.as_ref() {
			ledger.charge_work(u64::try_from(count).map_err(|_| Error::WorkLimit)?)?;
		}
		self.work = self
			.work
			.checked_add(count)
			.ok_or(Error::Budget("dispatch recipe work"))?;
		if self.work > self.limits.work {
			return Err(Error::Budget("dispatch recipe work"));
		}
		Ok(())
	}
	fn check_scratch(&self, scratch: usize) -> Result<()> {
		if self
			.storage_bytes
			.checked_add(scratch)
			.ok_or(Error::Budget("dispatch recipe storage"))?
			> self.limits.storage_bytes
		{
			return Err(Error::Budget("dispatch recipe storage"));
		}
		Ok(())
	}
}
fn extended_profile(inherited: &[bool], controls: &[Control], width: usize) -> Result<Vec<bool>> {
	let count = inherited
		.len()
		.checked_add(controls.len())
		.ok_or(Error::Budget("control profile"))?;
	if count > width {
		return Err(Error::Budget("control profile"));
	}
	let mut profile = Vec::new();
	profile
		.try_reserve_exact(count)
		.map_err(|_| Error::Budget("control profile allocation"))?;
	profile.extend(
		inherited
			.iter()
			.copied()
			.chain(controls.iter().map(|c| c.state() == ControlState::One)),
	);
	Ok(profile)
}

fn times(count: usize, uses: usize) -> Result<usize> {
	count
		.checked_mul(uses)
		.ok_or(Error::Budget("dispatch count overflow"))
}

fn units(amount: u64, uses: usize) -> Result<u64> {
	amount
		.checked_mul(u64::try_from(uses).map_err(|_| Error::WorkLimit)?)
		.ok_or(Error::Budget("recipe arithmetic"))
}
