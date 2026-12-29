//! A cloned finite schedule owns its buffers. Its source files, angle
//! targets, operand slices, provenance graph and evidence can outlive it.
use super::super::{INDEX_BYTES, StagedStorage};
use super::{Allocation, Arc, DefinitionStorage, RetainedStorage};
use crate::quantum::{BoundRegion, Error::StorageLimit, Operation, Result};

const HEADER: usize = size_of::<[usize; 2]>();

impl RetainedStorage {
	/// Reserve a region and provenance key, one per evidence record,
	/// and up to four per instruction (filename, angles and two slices).
	#[doc(hidden)]
	#[must_use]
	pub fn origin_walk(origin: &BoundRegion) -> (usize, usize) {
		let keys = origin
			.instructions()
			.len()
			.saturating_mul(4)
			.saturating_add(origin.provenance().evidence().len())
			.saturating_add(2);
		(
			origin.storage_walk_work().saturating_add(keys),
			origin
				.storage_walk_bytes()
				.saturating_add(keys.saturating_mul(INDEX_BYTES)),
		)
	}

	/// Charge each immutable finite origin once. Distinct region clones own
	/// separate instruction and dependency buffers, even for one snapshot.
	/// # Errors
	/// Rejects storage arithmetic overflow.
	#[doc(hidden)]
	pub fn origin(&mut self, origin: &Arc<BoundRegion>) -> Result<usize> {
		let mut key = DefinitionStorage(Allocation::Origin(origin.clone()), 0);
		if self.shared.contains(&key) {
			return Ok(0);
		}
		self.measure(|walk| {
			// Include the Arc headers of the region and its graph.
			let total = origin
				.measure_live(walk)?
				.checked_add(2 * HEADER)
				.ok_or(StorageLimit)?;
			let mut charge = Origin {
				total,
				private: total
					.checked_sub(walk.added.matrix_bytes())
					.ok_or(StorageLimit)?,
				walk,
			};
			let mut graph = origin
				.provenance()
				.retained_bytes()?
				.checked_add(HEADER)
				.ok_or(StorageLimit)?;
			for record in origin.provenance().evidence() {
				let bytes = record.retained_bytes();
				graph = graph.checked_sub(bytes).ok_or(StorageLimit)?;
				charge.split(Allocation::Evidence(record.clone()), bytes)?;
			}
			charge.split(
				Allocation::Provenance(origin.provenance_arc().clone()),
				graph,
			)?;
			for item in origin.instructions() {
				if let Some(source) = &item.source {
					let bytes = source
						.source()
						.len()
						.checked_add(size_of::<[usize; 3]>())
						.ok_or(StorageLimit)?;
					charge.split(Allocation::FileName(source.file_name()), bytes)?;
				}
				charge.split(
					Allocation::Angles(item.angle_targets.clone()),
					item.angle_target_storage_bytes()?,
				)?;
				charge.operands(&item.operation)?;
			}
			key.1 = charge.private;
			charge.walk.added.shared.insert(key);
			Ok(charge.total)
		})
	}
}

struct Origin<'a, 'b> {
	total: usize,
	private: usize,
	walk: &'a mut StagedStorage<'b>,
}

impl Origin<'_, '_> {
	// Remove each embedded charge from the private schedule. Only its
	// first appearance in a walk contributes to the live total.
	fn split(&mut self, allocation: Allocation, bytes: usize) -> Result<()> {
		let key = DefinitionStorage(allocation, bytes);
		self.private = self.private.checked_sub(bytes).ok_or(StorageLimit)?;
		if self.walk.prior.shared.contains(&key) || !self.walk.added.shared.insert(key) {
			self.total = self.total.checked_sub(bytes).ok_or(StorageLimit)?;
		}
		Ok(())
	}

	fn operands(&mut self, op: &Operation) -> Result<()> {
		// Keep the alignment allowance per occurrence. The header and
		// backing array agree with the immutable structured capture bank.
		fn size<T>(slice: &[T]) -> Result<usize> {
			size_of_val(slice).checked_add(HEADER).ok_or(StorageLimit)
		}
		match op {
			Operation::Gate {
				targets, controls, ..
			}
			| Operation::Numerical {
				targets, controls, ..
			}
			| Operation::Oracle {
				targets, controls, ..
			} => {
				self.split(Allocation::Targets(targets.clone()), size(targets)?)?;
				self.split(Allocation::Controls(controls.clone()), size(controls)?)
			}
			Operation::GlobalPhase { controls, .. } => {
				self.split(Allocation::Controls(controls.clone()), size(controls)?)
			}
			Operation::Barrier { qubits } => {
				self.split(Allocation::Targets(qubits.clone()), size(qubits)?)
			}
			Operation::Channel { targets, channel } => {
				self.split(Allocation::Targets(targets.clone()), size(targets)?)?;
				self.split(
					Allocation::Operators(channel.operator_storage()),
					size(channel.operators())?,
				)
			}
			Operation::Conditional { operation, .. } => self.operands(operation),
			Operation::Measure { .. } | Operation::Reset { .. } => Ok(()),
		}
	}
}
