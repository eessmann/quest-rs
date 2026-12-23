//! `QuEST` dispatch inventory and exact, dimensionless Native V2 scoring.
use super::{CommunicationCost, DeploymentKind, DeploymentSnapshot, OpaqueTrace};
use crate::{
	BudgetCategory, BudgetLedger, Error, Operation, RBig, Result,
	dispatch_recipe::{PreparedRecipeInventory, RecipeLimits},
};
use dashu_int::IBig;
use std::{num::NonZeroU32, sync::Arc};

/// Positive relative weights. A default state pass counts a read and a write.
/// Payload uses KiB. Communication uses multiples of the local state size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NativeWeights {
	pub preparation_kib: NonZeroU32,
	pub dispatch: NonZeroU32,
	pub state_pass: NonZeroU32,
	pub arithmetic: NonZeroU32,
	pub coordination: NonZeroU32,
	pub communication: NonZeroU32,
}

impl Default for NativeWeights {
	fn default() -> Self {
		let one = NonZeroU32::MIN;
		Self {
			preparation_kib: one,
			dispatch: one,
			state_pass: one.saturating_add(1),
			arithmetic: one,
			coordination: one,
			communication: one,
		}
	}
}

/// Additional known work per execution. An explicit contribution can never
/// discharge the opaque communication of an underlying distributed recipe.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct NativeOverhead {
	pub coordination_steps: u64,
	pub communication_bytes: u64,
}

/// Recipe quantities for one preparation and one execution. Arithmetic and
/// state passes are single-sided. The density factor is applied during scoring.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NativeCost {
	payload_bytes: u64,
	dispatches: u64,
	state_passes: u64,
	arithmetic: u64,
	overhead: NativeOverhead,
}

impl NativeCost {
	/// Forward and adjoint matrix payload, excluding allocator and device overhead.
	#[must_use]
	pub const fn payload_bytes(self) -> u64 {
		self.payload_bytes
	}
	#[must_use]
	pub const fn dispatches(self) -> u64 {
		self.dispatches
	}
	#[must_use]
	pub const fn state_passes(self) -> u64 {
		self.state_passes
	}
	#[must_use]
	pub const fn arithmetic(self) -> u64 {
		self.arithmetic
	}
	#[must_use]
	pub const fn overhead(self) -> NativeOverhead {
		self.overhead
	}

	pub(super) fn from_operations<'a>(
		width: usize,
		operations: impl Iterator<Item = &'a Operation>,
		deployment: DeploymentSnapshot,
		ledger: &BudgetLedger,
	) -> Result<Self> {
		let (work, bytes) = ledger.remaining()?;
		let _storage = ledger.reserve(BudgetCategory::Verification, 0, bytes)?;
		let allowance = ledger.reserve_work_allowance(work)?;
		let limits = RecipeLimits::new(
			usize::try_from(work).map_err(|_| Error::Budget("recipe work"))?,
			RecipeLimits::default().profiles(),
			usize::try_from(bytes).map_err(|_| Error::Budget("recipe storage"))?,
		)?;
		let density = deployment.kind() == DeploymentKind::DensityMatrix;
		let inventory =
			PreparedRecipeInventory::from_operations(width, operations, density, limits)?;
		allowance
			.commit(u64::try_from(inventory.work()).map_err(|_| Error::Budget("recipe work"))?)?;
		Ok(Self {
			payload_bytes: u64::try_from(inventory.payload_bytes())
				.map_err(|_| Error::Budget("payload cost"))?,
			dispatches: u64::try_from(inventory.native_dispatches())
				.map_err(|_| Error::Budget("dispatch cost"))?,
			state_passes: u64::try_from(inventory.logical_state_passes())
				.map_err(|_| Error::Budget("state pass cost"))?,
			arithmetic: inventory.arithmetic(),
			overhead: NativeOverhead::default(),
		})
	}

	pub(super) const fn with_overhead(mut self, overhead: NativeOverhead) -> Self {
		self.overhead = overhead;
		self
	}
}

/// Exact relative work, with the unknown communication component preserved.
/// Only the target may compare forecasts after checking their traces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeScore {
	preparation: RBig,
	known_per_execution: RBig,
	known_total: RBig,
	opaque: Option<Arc<OpaqueTrace>>,
}

impl NativeScore {
	#[must_use]
	pub const fn preparation(&self) -> &RBig {
		&self.preparation
	}
	#[must_use]
	pub const fn known_per_execution(&self) -> &RBig {
		&self.known_per_execution
	}
	#[must_use]
	pub const fn known_total(&self) -> &RBig {
		&self.known_total
	}
	#[must_use]
	pub fn opaque(&self) -> Option<&[u64]> {
		self.opaque.as_ref().map(|trace| trace.tokens())
	}

	#[expect(
		clippy::arithmetic_side_effects,
		reason = "Exact, bounded integer and rational arithmetic with nonzero validated denominators"
	)]
	pub(super) fn calculate(
		cost: NativeCost,
		weights: NativeWeights,
		deployment: DeploymentSnapshot,
		expected_executions: &RBig,
		communication: &CommunicationCost,
	) -> Self {
		let weighted =
			|amount: u64, weight: NonZeroU32| IBig::from(amount) * IBig::from(weight.get());
		let sides = match deployment.kind() {
			DeploymentKind::StateVector => 1u8,
			DeploymentKind::DensityMatrix => 2u8,
		};
		let preparation = RBig::from_parts_signed(
			weighted(cost.payload_bytes, weights.preparation_kib),
			IBig::from(1024u16),
		);
		let work = weighted(cost.dispatches, weights.dispatch)
			+ IBig::from(sides)
				* (weighted(cost.state_passes, weights.state_pass)
					+ weighted(cost.arithmetic, weights.arithmetic))
			+ weighted(cost.overhead.coordination_steps, weights.coordination);
		let (bytes, opaque) = match communication {
			CommunicationCost::Known(bytes) => (*bytes, None),
			CommunicationCost::Opaque(trace) => (0, Some(Arc::clone(trace))),
		};
		let local_bytes = IBig::from(deployment.local_amplitudes()) * IBig::from(16u8);
		let traffic = weighted(bytes, weights.communication)
			+ weighted(cost.overhead.communication_bytes, weights.communication);
		let known_per_execution = RBig::from(work) + RBig::from_parts_signed(traffic, local_bytes);
		let known_total = &preparation + expected_executions * &known_per_execution;
		Self {
			preparation,
			known_per_execution,
			known_total,
			opaque,
		}
	}
}
