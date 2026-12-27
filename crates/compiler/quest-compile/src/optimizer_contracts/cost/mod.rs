//! Deterministic selection for one deployment. Logical fusion estimates and
//! wall-clock measurements cannot be supplied as target forecasts.
mod clifford;
mod communication;
mod deployment;
mod native;

pub use clifford::CliffordCost;
pub(super) use clifford::reserve_depth;
pub use communication::{CommunicationCost, OpaqueTrace};
pub use deployment::{DeploymentKind, DeploymentSnapshot};
pub use native::{NativeCost, NativeOverhead, NativeScore, NativeWeights};

use crate::{
	BoundRegion, BudgetCategory, BudgetLedger, Error, FusedRegion, RBig, RegionPlan, Result,
	dispatch_recipe::ForecastOperation,
};
use dashu_base::BitTest;
use dashu_int::IBig;
use std::{cmp::Ordering, sync::Arc};

/// Versioned objectives. A weight change selects a different native policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CostProfile {
	NativeV2(NativeWeights),
	CliffordTV2,
}

impl Default for CostProfile {
	fn default() -> Self {
		Self::NativeV2(NativeWeights::default())
	}
}

/// A forecast carries exactly the quantities required by its objective.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Objective {
	Native(NativeWeights, NativeCost),
	CliffordT(CliffordCost),
}

/// One plan on one deployment. Only the target can attach communication
/// evidence. Expected executions are applied later, equally to both plans.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetForecast {
	deployment: DeploymentSnapshot,
	objective: Objective,
	communication: CommunicationCost,
}

impl TargetForecast {
	#[must_use]
	pub const fn deployment(&self) -> DeploymentSnapshot {
		self.deployment
	}
	#[must_use]
	pub const fn profile(&self) -> CostProfile {
		match self.objective {
			Objective::Native(weights, _) => CostProfile::NativeV2(weights),
			Objective::CliffordT(_) => CostProfile::CliffordTV2,
		}
	}
	#[must_use]
	pub const fn native(&self) -> Option<NativeCost> {
		match self.objective {
			Objective::Native(_, cost) => Some(cost),
			Objective::CliffordT(_) => None,
		}
	}
	#[must_use]
	pub const fn clifford(&self) -> Option<CliffordCost> {
		match self.objective {
			Objective::CliffordT(cost) => Some(cost),
			Objective::Native(..) => None,
		}
	}
	#[must_use]
	pub const fn communication(&self) -> &CommunicationCost {
		&self.communication
	}

	/// Set the known per-execution overhead outside the gate recipes.
	/// The distributed trace remains attached even when some traffic is known.
	/// # Errors
	/// Rejects communication on local registers and non-native forecasts.
	pub fn with_overhead(mut self, overhead: NativeOverhead) -> Result<Self> {
		if !self.deployment.distributed() && overhead.communication_bytes != 0 {
			return Err(Error::Unsupported("communication on local register"));
		}
		let Objective::Native(_, ref mut cost) = self.objective else {
			return Err(Error::Unsupported("overhead requires native forecast"));
		};
		*cost = cost.with_overhead(overhead);
		Ok(self)
	}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CostComparison {
	Better,
	Equal,
	Worse,
	Unscorable,
}

/// Scoring policy for one register and an exact expected number of executions.
#[derive(Debug, Clone)]
pub struct OptimizationTarget {
	deployment: DeploymentSnapshot,
	expected_executions: RBig,
	profile: CostProfile,
}

impl OptimizationTarget {
	/// # Errors
	/// Rejects nonpositive execution counts and rationals exceeding the bit budget.
	pub fn new(
		deployment: DeploymentSnapshot,
		expected_executions: RBig,
		profile: CostProfile,
	) -> Result<Self> {
		if expected_executions.numerator() <= &IBig::ZERO
			|| expected_executions.numerator().bit_len() > 16_384
			|| expected_executions.denominator().bit_len() > 16_384
		{
			return Err(Error::Budget("optimizer expected executions"));
		}
		Ok(Self {
			deployment,
			expected_executions,
			profile,
		})
	}
	/// # Errors
	/// Applies the same validation as [`Self::new`] with one requested execution.
	pub fn once(deployment: DeploymentSnapshot, profile: CostProfile) -> Result<Self> {
		Self::new(deployment, RBig::ONE, profile)
	}
	#[must_use]
	pub const fn deployment(&self) -> DeploymentSnapshot {
		self.deployment
	}
	#[must_use]
	pub const fn expected_executions(&self) -> &RBig {
		&self.expected_executions
	}
	#[must_use]
	pub const fn profile(&self) -> CostProfile {
		self.profile
	}

	/// Forecast a complete plan with the register's actual representation and placement.
	/// # Errors
	/// Rejects width mismatch, unsupported operations and exhausted budgets.
	pub fn forecast(&self, plan: &RegionPlan, ledger: &BudgetLedger) -> Result<TargetForecast> {
		if plan.num_qubits() != self.deployment.width() {
			return Err(Error::Budget("optimizer target width"));
		}
		self.forecast_embedded(plan, ledger)
	}

	/// Forecast a fragment whose wire placement stays fixed across candidates.
	/// Local state size always comes from the full deployment.
	/// # Errors
	/// Rejects excess width, unsupported operations and exhausted budgets.
	pub fn forecast_embedded(
		&self,
		plan: &RegionPlan,
		ledger: &BudgetLedger,
	) -> Result<TargetForecast> {
		if plan.num_qubits() > self.deployment.width() {
			return Err(Error::Budget("optimizer embedded width"));
		}
		let objective = match self.profile {
			CostProfile::NativeV2(_) => {
				return self.forecast_operations(
					plan.num_qubits(),
					plan.instructions()
						.iter()
						.map(crate::Instruction::operation),
					ledger,
				);
			}
			CostProfile::CliffordTV2 => {
				Objective::CliffordT(CliffordCost::from_plan(plan, ledger)?)
			}
		};
		self.with_trace(
			objective,
			plan.instructions()
				.iter()
				.map(crate::Instruction::operation),
			ledger,
		)
	}

	/// Borrow an admitted gate or matrix sequence. Native scoring needs its
	/// ordered operations and placement, without a graph or binding copy.
	pub(crate) fn forecast_operations<'a>(
		&self,
		width: usize,
		operations: impl Iterator<Item = impl Into<ForecastOperation<'a>>> + Clone,
		ledger: &BudgetLedger,
	) -> Result<TargetForecast> {
		let CostProfile::NativeV2(weights) = self.profile else {
			return Err(Error::Unsupported("native forecast required"));
		};
		if width > self.deployment.width() {
			return Err(Error::Budget("optimizer embedded width"));
		}
		let native =
			NativeCost::from_operations(width, operations.clone(), self.deployment, ledger)?;
		self.with_trace(Objective::Native(weights, native), operations, ledger)
	}

	fn with_trace<'a>(
		&self,
		objective: Objective,
		operations: impl Iterator<Item = impl Into<ForecastOperation<'a>>> + Clone,
		ledger: &BudgetLedger,
	) -> Result<TargetForecast> {
		let communication = if self.deployment.distributed() {
			CommunicationCost::from_operations(operations, ledger)?
		} else {
			CommunicationCost::known(0)
		};
		Ok(TargetForecast {
			deployment: self.deployment,
			objective,
			communication,
		})
	}

	/// Admit the temporary plan once for terminal, beam and structured scoring.
	pub(crate) fn forecast_bound(
		&self,
		bound: &BoundRegion,
		ledger: &BudgetLedger,
	) -> Result<TargetForecast> {
		if matches!(self.profile, CostProfile::NativeV2(_)) {
			return self.forecast_operations(
				bound.num_qubits(),
				bound
					.instructions()
					.iter()
					.map(crate::Instruction::operation),
				ledger,
			);
		}
		let items = bound
			.instructions()
			.len()
			.checked_add(bound.dependencies().len())
			.ok_or(Error::Budget("forecast work"))?;
		let work = items
			.checked_mul(64)
			.ok_or(Error::Budget("forecast work"))?;
		ledger.reserve(
			BudgetCategory::Verification,
			u64::try_from(work).map_err(|_| Error::Budget("forecast work"))?,
			0,
		)?;
		let _walk = ledger.reserve(
			BudgetCategory::Verification,
			u64::try_from(bound.storage_walk_work()).map_err(|_| Error::WorkLimit)?,
			u64::try_from(bound.storage_walk_bytes()).map_err(|_| Error::StorageLimit)?,
		)?;
		let bytes = bound
			.retained_bytes()?
			.checked_sub(bound.matrix_bytes())
			.ok_or(Error::StorageLimit)?
			.checked_add(
				bound
					.instructions()
					.len()
					.checked_mul(128)
					.ok_or(Error::Budget("forecast storage"))?,
			)
			.ok_or(Error::Budget("forecast storage"))?;
		let _copy = ledger.reserve(
			BudgetCategory::Verification,
			0,
			u64::try_from(bytes).map_err(|_| Error::Budget("forecast storage"))?,
		)?;
		self.forecast_embedded(&bound.clone().plan()?, ledger)
	}

	/// Forecast a terminal `FusedRegion` without converting it back to `BoundRegion`.
	pub(crate) fn forecast_fused(
		&self,
		fused: &FusedRegion,
		ledger: &BudgetLedger,
	) -> Result<TargetForecast> {
		if fused.num_qubits() > self.deployment.width() {
			return Err(Error::Budget("optimizer embedded width"));
		}
		if matches!(self.profile, CostProfile::NativeV2(_)) {
			return self.forecast_operations(
				fused.num_qubits(),
				fused
					.instructions()
					.iter()
					.map(crate::Instruction::operation),
				ledger,
			);
		}
		let objective = Objective::CliffordT(CliffordCost::from_fused(fused, ledger)?);
		self.with_trace(
			objective,
			fused
				.instructions()
				.iter()
				.map(crate::Instruction::operation),
			ledger,
		)
	}

	fn validate(&self, forecast: &TargetForecast) -> Result<()> {
		if self.deployment != forecast.deployment || self.profile != forecast.profile() {
			return Err(Error::Unsupported(
				"forecast profile or deployment mismatch",
			));
		}
		Ok(())
	}

	/// Compute the exact one-time, per-execution and total known components.
	/// # Errors
	/// Rejects a different deployment, weight set or non-native objective.
	pub fn native_score(&self, forecast: &TargetForecast) -> Result<NativeScore> {
		self.validate(forecast)?;
		let Objective::Native(weights, cost) = forecast.objective else {
			return Err(Error::Unsupported("native score requires native forecast"));
		};
		Ok(NativeScore::calculate(
			cost,
			weights,
			self.deployment,
			&self.expected_executions,
			&forecast.communication,
		))
	}

	/// Compare only forecasts for this deployment and objective. Different
	/// opaque traces stay incomparable even when the known score improves.
	/// # Errors
	/// Rejects mismatched deployments, profiles or weights.
	pub fn compare(
		&self,
		candidate: &TargetForecast,
		baseline: &TargetForecast,
	) -> Result<CostComparison> {
		self.validate(candidate)?;
		self.validate(baseline)?;
		if candidate.communication != baseline.communication
			&& (matches!(candidate.communication, CommunicationCost::Opaque(_))
				|| matches!(baseline.communication, CommunicationCost::Opaque(_)))
		{
			return Ok(CostComparison::Unscorable);
		}
		let ordering = match (candidate.objective, baseline.objective) {
			(Objective::CliffordT(a), Objective::CliffordT(b)) => a.cmp(&b),
			(Objective::Native(..), Objective::Native(..)) => self
				.native_score(candidate)?
				.known_total()
				.cmp(self.native_score(baseline)?.known_total()),
			_ => return Err(Error::Unsupported("forecast objective mismatch")),
		};
		Ok(match ordering {
			Ordering::Less => CostComparison::Better,
			Ordering::Equal => CostComparison::Equal,
			Ordering::Greater => CostComparison::Worse,
		})
	}

	/// Bound repeated ordered-trace comparisons during search.
	pub(crate) fn compare_in_search(
		&self,
		candidate: &TargetForecast,
		baseline: &TargetForecast,
		ledger: &BudgetLedger,
	) -> Result<CostComparison> {
		// Two exact scores and their cross products. Cost terms are at most
		// 96 bits each, with a 64-bit deployment divisor and a 10-bit KiB scale.
		let _scores = if matches!(self.profile, CostProfile::NativeV2(_)) {
			let bits = self
				.expected_executions
				.numerator()
				.bit_len()
				.max(self.expected_executions.denominator().bit_len());
			let limbs = u64::try_from(bits.div_ceil(64))
				.map_err(|_| Error::WorkLimit)?
				.saturating_add(4);
			let work = limbs.saturating_mul(limbs).saturating_mul(16);
			Some(ledger.reserve(
				BudgetCategory::Verification,
				work,
				limbs.saturating_mul(512),
			)?)
		} else {
			None
		};
		if let (CommunicationCost::Opaque(a), CommunicationCost::Opaque(b)) =
			(&candidate.communication, &baseline.communication)
			&& !Arc::ptr_eq(a, b)
			&& a.tokens().len() == b.tokens().len()
		{
			let work = u64::try_from(a.tokens().len())
				.map_err(|_| Error::Budget("trace comparison work"))?;
			ledger.reserve(BudgetCategory::Verification, work, 0)?;
		}
		self.compare(candidate, baseline)
	}
}
