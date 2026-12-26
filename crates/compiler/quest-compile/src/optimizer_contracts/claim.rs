//! Scoped semantic claims, portable claim algebra, and historical persisted claim records.
use crate::{BoundSnapshotId, FusedSnapshotId, RBig, RegionSnapshotId};
use dashu_base::BitTest;
use quest_language::ssa;
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU64, Ordering};

/// Typed identity of an immutable compiler or terminal target publication.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OptimizerSnapshot {
	Region(RegionSnapshotId),
	Bound(BoundSnapshotId),
	Structured(ssa::SnapshotId),
	Fused(FusedSnapshotId),
	Target(TargetSnapshotId),
}

static NEXT_TARGET_SNAPSHOT: AtomicU64 = AtomicU64::new(1);

/// Process-local identity of one immutable terminal target publication.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TargetSnapshotId(u64);

impl TargetSnapshotId {
	#[must_use]
	pub const fn value(self) -> u64 {
		self.0
	}
}

/// Mint a fresh unique identity for one new terminal target publication.
/// # Errors
/// Rejects exhausted target snapshot identifiers.
pub fn fresh_target_snapshot_id() -> crate::Result<TargetSnapshotId> {
	let id = NEXT_TARGET_SNAPSHOT
		.try_update(Ordering::Relaxed, Ordering::Relaxed, |value| {
			value.checked_add(1)
		})
		.map_err(|_| crate::Error::Budget("target snapshot identifiers"))?;
	Ok(TargetSnapshotId(id))
}

/// A semantic guarantee independent of target cost and resource admission.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PassClaim {
	/// The input snapshot was returned intact.
	Unchanged,
	/// Guarded algebraic identities preserve the ideal action.
	ExactAlgebra,
	/// An independent replay established ideal equivalence.
	ExactReplayed,
	/// Only the named replacements carry error certificates.
	LocalCertified,
	/// The certified contributions compose through the entire program.
	GlobalCertified,
	/// A binary64 product can change rounding. No error bound is established.
	NumericalRounding,
}

/// Guarantees permitted in strictly portable stages and persisted v5 artifacts.
/// `NumericalRounding` is unrepresentable by construction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PortableClaimKind {
	Unchanged,
	ExactAlgebra,
	ExactReplayed,
	LocalCertified,
	GlobalCertified,
}

impl From<PortableClaimKind> for PassClaim {
	fn from(value: PortableClaimKind) -> Self {
		match value {
			PortableClaimKind::Unchanged => Self::Unchanged,
			PortableClaimKind::ExactAlgebra => Self::ExactAlgebra,
			PortableClaimKind::ExactReplayed => Self::ExactReplayed,
			PortableClaimKind::LocalCertified => Self::LocalCertified,
			PortableClaimKind::GlobalCertified => Self::GlobalCertified,
		}
	}
}

impl TryFrom<PassClaim> for PortableClaimKind {
	type Error = crate::Error;

	fn try_from(value: PassClaim) -> crate::Result<Self> {
		match value {
			PassClaim::Unchanged => Ok(Self::Unchanged),
			PassClaim::ExactAlgebra => Ok(Self::ExactAlgebra),
			PassClaim::ExactReplayed => Ok(Self::ExactReplayed),
			PassClaim::LocalCertified => Ok(Self::LocalCertified),
			PassClaim::GlobalCertified => Ok(Self::GlobalCertified),
			PassClaim::NumericalRounding => Err(crate::Error::Unsupported(
				"numerical rounding is not a portable claim",
			)),
		}
	}
}

/// Snapshot identities that may appear inside persisted portable Artifact v5 records.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum PersistedSnapshot {
	Region(RegionSnapshotId),
	Bound(BoundSnapshotId),
	Structured(ssa::SnapshotId),
}

impl TryFrom<OptimizerSnapshot> for PersistedSnapshot {
	type Error = crate::Error;

	fn try_from(value: OptimizerSnapshot) -> crate::Result<Self> {
		match value {
			OptimizerSnapshot::Region(id) => Ok(Self::Region(id)),
			OptimizerSnapshot::Bound(id) => Ok(Self::Bound(id)),
			OptimizerSnapshot::Structured(id) => Ok(Self::Structured(id)),
			OptimizerSnapshot::Fused(_) | OptimizerSnapshot::Target(_) => Err(
				crate::Error::Unsupported("non-portable snapshot in persisted claim"),
			),
		}
	}
}

/// Historical portable claim entry persisted inside Artifact v5.
/// Explicitly historical data on reload, never a live equivalence proof.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PortableClaimEntry {
	pub input: PersistedSnapshot,
	pub output: PersistedSnapshot,
	pub kind: PortableClaimKind,
}

/// Unforgeable portable scoped claim between two portable snapshots.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PortableScopedClaim {
	input: OptimizerSnapshot,
	output: OptimizerSnapshot,
	kind: PortableClaimKind,
}

impl PortableScopedClaim {
	#[must_use]
	pub const fn input(&self) -> OptimizerSnapshot {
		self.input
	}

	#[must_use]
	pub const fn output(&self) -> OptimizerSnapshot {
		self.output
	}

	#[must_use]
	pub const fn kind(&self) -> PortableClaimKind {
		self.kind
	}

	#[must_use]
	pub const fn into_scoped_claim(self) -> ScopedClaim {
		let kind = match self.kind {
			PortableClaimKind::Unchanged => PassClaim::Unchanged,
			PortableClaimKind::ExactAlgebra => PassClaim::ExactAlgebra,
			PortableClaimKind::ExactReplayed => PassClaim::ExactReplayed,
			PortableClaimKind::LocalCertified => PassClaim::LocalCertified,
			PortableClaimKind::GlobalCertified => PassClaim::GlobalCertified,
		};
		ScopedClaim {
			input: self.input,
			output: self.output,
			kind,
		}
	}

	pub(crate) const fn unchanged(input: OptimizerSnapshot) -> Self {
		Self {
			input,
			output: input,
			kind: PortableClaimKind::Unchanged,
		}
	}

	pub(crate) const fn changed(self, output: OptimizerSnapshot, kind: PortableClaimKind) -> Self {
		Self {
			input: self.input,
			output,
			kind,
		}
	}

	/// Compose two contiguous portable claims (`self.output == next.input`).
	/// # Errors
	/// Rejects non-contiguous snapshot identities.
	pub fn compose(self, next: Self) -> crate::Result<Self> {
		if self.output != next.input {
			return Err(crate::Error::InvalidId);
		}
		let kind = compose_portable_kind(self.kind, next.kind);
		Ok(Self {
			input: self.input,
			output: next.output,
			kind,
		})
	}

	pub(crate) fn from_scoped(claim: ScopedClaim) -> crate::Result<Self> {
		Ok(Self {
			input: claim.input,
			output: claim.output,
			kind: PortableClaimKind::try_from(claim.kind)?,
		})
	}

	/// Convert to a persisted historical entry for Artifact v5 export.
	/// # Errors
	/// Rejects fused or target snapshot identities.
	pub fn to_entry(self) -> crate::Result<PortableClaimEntry> {
		Ok(PortableClaimEntry {
			input: PersistedSnapshot::try_from(self.input)?,
			output: PersistedSnapshot::try_from(self.output)?,
			kind: self.kind,
		})
	}
}

const fn compose_portable_kind(a: PortableClaimKind, b: PortableClaimKind) -> PortableClaimKind {
	use PortableClaimKind::{
		ExactAlgebra, ExactReplayed, GlobalCertified, LocalCertified, Unchanged,
	};
	match (a, b) {
		(_, Unchanged) => a,
		(Unchanged, kind) => kind,
		(LocalCertified, _) | (_, LocalCertified) => LocalCertified,
		(GlobalCertified, _) | (_, GlobalCertified) => GlobalCertified,
		(ExactAlgebra, _) | (_, ExactAlgebra) => ExactAlgebra,
		(ExactReplayed, ExactReplayed) => ExactReplayed,
	}
}

/// Claim-and-provenance lineage carried by portable stage values and `Program<Executable>`.
#[derive(Debug, Clone)]
pub struct PortableProvenance {
	claim: PortableScopedClaim,
	selected_steps: Vec<PortableScopedClaim>,
	pre_bind_claim: Option<PortableScopedClaim>,
	cumulative_error: Option<RBig>,
	historical_claims: Vec<PortableClaimEntry>,
}

impl PortableProvenance {
	pub(crate) const fn unchanged(snapshot: OptimizerSnapshot) -> Self {
		Self {
			claim: PortableScopedClaim::unchanged(snapshot),
			selected_steps: Vec::new(),
			pre_bind_claim: None,
			cumulative_error: None,
			historical_claims: Vec::new(),
		}
	}

	pub(crate) const fn with_history(
		snapshot: OptimizerSnapshot,
		historical_claims: Vec<PortableClaimEntry>,
	) -> Self {
		Self {
			claim: PortableScopedClaim::unchanged(snapshot),
			selected_steps: Vec::new(),
			pre_bind_claim: None,
			cumulative_error: None,
			historical_claims,
		}
	}

	// Charge the capacity of the two independent vectors, including historical
	// entries loaded from artifacts. A new step can grow only the live path.
	fn step_capacity(&self) -> usize {
		let capacity = self.selected_steps.capacity();
		if self.selected_steps.len() < capacity {
			capacity
		} else {
			capacity.saturating_mul(2).max(4)
		}
	}

	fn storage(&self, steps: usize) -> crate::Result<usize> {
		let error = self.cumulative_error.as_ref().map_or(0, |bound| {
			bound
				.numerator()
				.bit_len()
				.div_ceil(8)
				.saturating_add(bound.denominator().bit_len().div_ceil(8))
				.saturating_mul(2)
				.saturating_add(64)
		});
		steps
			.checked_mul(size_of::<PortableScopedClaim>())
			.and_then(|n| {
				n.checked_add(
					self.historical_claims
						.capacity()
						.checked_mul(size_of::<PortableClaimEntry>())?,
				)
			})
			.and_then(|n| n.checked_add(error))
			.ok_or(crate::Error::StorageLimit)
	}

	pub(crate) fn heap_bytes(&self) -> crate::Result<usize> {
		self.storage(self.selected_steps.capacity())
	}

	pub(crate) fn step_bytes(&self) -> crate::Result<u64> {
		u64::try_from(self.storage(self.step_capacity())?).map_err(|_| crate::Error::StorageLimit)
	}

	pub(crate) fn into_cumulative_error(self) -> Option<RBig> {
		self.cumulative_error
	}

	pub(crate) fn advance(
		&mut self,
		step: PortableScopedClaim,
		error_increment: Option<&RBig>,
	) -> crate::Result<()> {
		if step.kind() == PortableClaimKind::Unchanged && self.claim.output() == step.input() {
			self.claim = self.claim.compose(step)?;
			return Ok(());
		}
		let claim = self.claim.compose(step)?;
		// Use exactly the growth admitted by step_bytes, independent of Vec's
		// preferred growth factor.
		self.selected_steps.reserve_exact(
			self.step_capacity()
				.saturating_sub(self.selected_steps.len()),
		);
		self.claim = claim;
		self.selected_steps.push(step);
		if let Some(increment) = error_increment {
			let next = self.cumulative_error.as_ref().map_or_else(
				|| increment.clone(),
				|existing| std::ops::Add::add(existing, increment),
			);
			self.cumulative_error = Some(next);
		}
		Ok(())
	}

	pub(crate) const fn reanchor_after_transition(&mut self, next_snapshot: OptimizerSnapshot) {
		if self.pre_bind_claim.is_none()
			&& matches!(self.claim.output(), OptimizerSnapshot::Region(_))
		{
			self.pre_bind_claim = Some(self.claim);
		}
		let kind = self.claim.kind();
		self.claim = PortableScopedClaim {
			input: next_snapshot,
			output: next_snapshot,
			kind,
		};
	}

	/// Active scoped claim for the current representation (`Region`, `Bound`, or `Structured`).
	#[must_use]
	pub const fn claim(&self) -> &PortableScopedClaim {
		&self.claim
	}

	/// Contiguous selected portable steps in application order.
	#[must_use]
	pub fn selected_steps(&self) -> &[PortableScopedClaim] {
		&self.selected_steps
	}

	/// Pre-bind portable claim retained across `bind` / `specialize`.
	#[must_use]
	pub const fn pre_bind_claim(&self) -> Option<&PortableScopedClaim> {
		self.pre_bind_claim.as_ref()
	}

	/// Exact triangle-inequality sum of certified error allowances; `Some` only when `GlobalCertified`.
	#[must_use]
	pub const fn operator_error_bound(&self) -> Option<&RBig> {
		if matches!(self.claim.kind(), PortableClaimKind::GlobalCertified) {
			self.cumulative_error.as_ref()
		} else {
			None
		}
	}

	/// Exact sum of local error allowances (present for both `LocalCertified` and `GlobalCertified`).
	#[must_use]
	pub const fn cumulative_error(&self) -> Option<&RBig> {
		self.cumulative_error.as_ref()
	}

	/// Historical portable claims loaded from a v5 artifact (data, not live proofs).
	#[must_use]
	pub fn historical_claims(&self) -> &[PortableClaimEntry] {
		&self.historical_claims
	}

	/// Export all live selected steps (or active non-unchanged claim) plus prior history.
	/// # Errors
	/// Rejects non-portable snapshots.
	pub fn export_entries(&self) -> crate::Result<Vec<PortableClaimEntry>> {
		let mut entries = self.historical_claims.clone();
		if !self.selected_steps.is_empty() {
			for &step in &self.selected_steps {
				entries.push(step.to_entry()?);
			}
		} else if let Some(pre) = self.pre_bind_claim
			&& pre.kind() != PortableClaimKind::Unchanged
		{
			entries.push(pre.to_entry()?);
		} else if self.claim.kind() != PortableClaimKind::Unchanged {
			entries.push(self.claim.to_entry()?);
		}
		Ok(entries)
	}
}

/// An immutable guarantee between two publications of the same representation.
/// Ideal equivalence alone makes no promise of bit-identical execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScopedClaim {
	input: OptimizerSnapshot,
	output: OptimizerSnapshot,
	kind: PassClaim,
}

impl ScopedClaim {
	#[must_use]
	pub const fn input(&self) -> OptimizerSnapshot {
		self.input
	}

	#[must_use]
	pub const fn output(&self) -> OptimizerSnapshot {
		self.output
	}

	#[must_use]
	pub const fn kind(&self) -> PassClaim {
		self.kind
	}

	pub(crate) const fn unchanged(input: OptimizerSnapshot) -> Self {
		Self {
			input,
			output: input,
			kind: PassClaim::Unchanged,
		}
	}

	/// Compose two contiguous claims (`self.output == next.input`).
	/// Rejects any non-`Unchanged` step following `PassClaim::NumericalRounding`.
	/// # Errors
	/// Rejects non-contiguous snapshot IDs or post-rounding transitions.
	pub fn compose(self, next: Self) -> crate::Result<Self> {
		self.then(next)
	}

	/// Fold only contiguous, selected publications. The beam admits global
	/// steps against a single cumulative allowance before composition.
	pub(crate) fn then(self, next: Self) -> crate::Result<Self> {
		use PassClaim::{
			ExactAlgebra, ExactReplayed, GlobalCertified, LocalCertified, NumericalRounding,
			Unchanged,
		};
		if self.output != next.input {
			return Err(crate::Error::InvalidId);
		}
		let kind = match (self.kind, next.kind) {
			(_, Unchanged) => self.kind,
			(Unchanged, kind) => kind,
			(NumericalRounding, _) => {
				return Err(crate::Error::Unsupported(
					"cannot compose a rewrite step after numerical rounding",
				));
			}
			(_, NumericalRounding) => NumericalRounding,
			(LocalCertified, _) | (_, LocalCertified) => LocalCertified,
			(GlobalCertified, _) | (_, GlobalCertified) => GlobalCertified,
			(ExactAlgebra, _) | (_, ExactAlgebra) => ExactAlgebra,
			(ExactReplayed, ExactReplayed) => ExactReplayed,
		};
		Ok(self.changed(next.output, kind))
	}

	pub(crate) const fn changed(self, output: OptimizerSnapshot, kind: PassClaim) -> Self {
		Self {
			output,
			kind,
			..self
		}
	}

	/// Transition a portable claim into a terminal snapshot (such as `Fused` or `Target`)
	/// while preserving monotonicity.
	pub(crate) const fn into_terminal(self, output: OptimizerSnapshot, kind: PassClaim) -> Self {
		let merged = match (self.kind, kind) {
			(PassClaim::NumericalRounding, _) | (_, PassClaim::NumericalRounding) => {
				PassClaim::NumericalRounding
			}
			(prev, PassClaim::Unchanged) => prev,
			(PassClaim::Unchanged, next) => next,
			(PassClaim::LocalCertified, _) | (_, PassClaim::LocalCertified) => {
				PassClaim::LocalCertified
			}
			(PassClaim::GlobalCertified, _) | (_, PassClaim::GlobalCertified) => {
				PassClaim::GlobalCertified
			}
			(PassClaim::ExactAlgebra, _) | (_, PassClaim::ExactAlgebra) => PassClaim::ExactAlgebra,
			(PassClaim::ExactReplayed, PassClaim::ExactReplayed) => PassClaim::ExactReplayed,
		};
		Self {
			input: self.input,
			output,
			kind: merged,
		}
	}
}
