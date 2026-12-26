//! The live link from a bound executable through an ideal rewrite and back.
use crate::{
	BoundRegion, BudgetCategory, BudgetLease, BudgetLedger, Error, OptimizerSnapshot, ParameterId,
	PassClaim, QuantumRegion, RegionSnapshotId, Result, ScopedClaim,
};
use std::{collections::BTreeMap, sync::Arc};

/// A report clone shares both the original binding and its reservation.
#[derive(Debug)]
pub struct SourceBinding {
	source: RegionSnapshotId,
	values: BTreeMap<ParameterId, f64>,
	_storage: Option<BudgetLease>,
}

impl SourceBinding {
	pub(crate) const fn view(&self) -> (RegionSnapshotId, &BTreeMap<ParameterId, f64>) {
		(self.source, &self.values)
	}
}

/// A bound pass may use a reconstructed ideal snapshot with a different
/// identity. Rebind that exact snapshot and compare the complete executable
/// before accepting any claim that starts there.
pub struct BoundReplay<'a> {
	source: &'a BoundRegion,
	input: RegionSnapshotId,
	pairs: Vec<(ParameterId, f64)>,
}

impl<'a> BoundReplay<'a> {
	pub(crate) fn verify(source: &'a BoundRegion, ideal: &QuantumRegion) -> Result<Self> {
		let mut pairs = Vec::new();
		pairs
			.try_reserve_exact(source.binding_storage().len())
			.map_err(|_| Error::Budget("replay bindings"))?;
		pairs.extend(
			source
				.binding_storage()
				.iter()
				.map(|(&id, &value)| (id, value)),
		);
		let rebound = ideal.clone().bind(&pairs)?;
		if rebound.num_qubits() != source.num_qubits()
			|| rebound.num_bits() != source.num_bits()
			|| !Arc::ptr_eq(rebound.provenance_arc(), source.provenance_arc())
			|| rebound.dependencies() != source.dependencies()
			|| rebound.instructions() != source.instructions()
		{
			return Err(Error::InvalidId);
		}
		Ok(Self {
			source,
			input: ideal.snapshot_id(),
			pairs,
		})
	}

	pub(crate) fn bind(&self, candidate: QuantumRegion) -> Result<BoundRegion> {
		candidate.bind(&self.pairs)
	}

	pub(crate) fn publish(
		self,
		candidate: &BoundRegion,
		link: ScopedClaim,
		ledger: Option<&BudgetLedger>,
		charge_binding: impl FnOnce(usize) -> Result<()>,
	) -> Result<(ScopedClaim, Arc<SourceBinding>)> {
		if link.input() != OptimizerSnapshot::Region(self.input)
			|| link.output() != OptimizerSnapshot::Region(candidate.source_snapshot_id())
			|| !matches!(
				link.kind(),
				PassClaim::ExactAlgebra | PassClaim::ExactReplayed
			)
			|| !candidate
				.binding_storage()
				.iter()
				.map(|(p, v)| (*p, v.to_bits()))
				.eq(self.pairs.iter().map(|(p, v)| (*p, v.to_bits())))
		{
			return Err(Error::InvalidId);
		}
		self.source.check_exact_rewrite(
			candidate.instructions(),
			candidate.dependencies(),
			candidate.provenance(),
		)?;
		let claim = ScopedClaim::unchanged(OptimizerSnapshot::Bound(self.source.snapshot_id()))
			.changed(
				OptimizerSnapshot::Bound(candidate.snapshot_id()),
				link.kind(),
			);
		// Parity already reserves its local work from the request ledger.
		// Charge that allowance or the search ledger directly, exactly once.
		charge_binding(self.pairs.len())?;
		// Standalone symbolic parity includes this map in its overlap bound.
		// In a request the report holds its own lease through the last clone.
		let storage = ledger
			.map(|ledger| {
				let count = u64::try_from(self.pairs.len()).map_err(|_| Error::StorageLimit)?;
				// A full B-tree node per entry plus the shared report record.
				let bytes = count
					.checked_mul(512)
					.and_then(|bytes| bytes.checked_add(256))
					.ok_or(Error::StorageLimit)?;
				ledger.reserve(BudgetCategory::Provenance, 0, bytes)
			})
			.transpose()?;
		Ok((
			claim,
			Arc::new(SourceBinding {
				source: self.source.source_snapshot_id(),
				values: self.source.binding_storage().clone(),
				_storage: storage,
			}),
		))
	}
}
