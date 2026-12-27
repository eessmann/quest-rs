//! Charge the immutable bank separately from the candidate and CFG scratch.
use super::{Captures, SemanticError};
use crate::{
	Angle, MatrixPolicy, NumericalOperator, QuantumPayload, diagnostic::ResourceKind,
	matrix::MatrixStorage, semantic::retained::sum,
};
use std::collections::BTreeMap;

fn bytes<T>(count: usize) -> Result<usize, SemanticError> {
	count
		.checked_mul(size_of::<T>())
		.ok_or_else(|| SemanticError::budget("capture storage overflow"))
}

fn admit(retained: usize, scratch: usize, limit: usize) -> Result<(), SemanticError> {
	let requested = sum([retained, scratch])?;
	if requested > limit {
		return Err(SemanticError::limit(
			ResourceKind::StorageBytes,
			requested,
			limit,
			"capture verification storage",
		));
	}
	Ok(())
}

// Reserve a full root and at most one more node per five entries.
// A node has up to eleven pairs and twelve edges, plus its header.
fn tree<T>(count: usize) -> Result<usize, SemanticError> {
	let node = sum([bytes::<(usize, T)>(11)?, bytes::<usize>(16)?])?;
	let nodes = if count == 0 { 0 } else { sum([1, count / 5])? };
	sum([
		size_of::<BTreeMap<usize, T>>(),
		nodes
			.checked_mul(node)
			.ok_or_else(|| SemanticError::budget("capture index storage overflow"))?,
	])
}

// Source storage walks use a doubling stack of references. Charge that
// traversal before inspecting a symbolic angle. Later evaluate one angle at
// a time. Allow four copies for the traversal and live disjoint subexpressions,
// plus space for 32 pairs of 16,384-bit coefficients widened by the
// 4,096-bit pi enclosure and intermediate binary64 rounding operations.
fn angle_storage(
	angle: &Angle,
	retained: usize,
	limit: usize,
) -> Result<(usize, usize), SemanticError> {
	if angle.is_exact() {
		let nodes = angle
			.equivalence_work_estimate()
			.ok()
			.and_then(|n| usize::try_from(n).ok())
			.ok_or_else(|| SemanticError::budget("angle source nodes"))?;
		let stack = bytes::<[usize; 2]>(nodes.max(2))?;
		admit(retained, stack, limit)?;
	}
	let heap = angle
		.retained_bytes()
		.map_err(|_| SemanticError::budget("angle capture storage"))?;
	Ok((sum([retained, heap])?, replay_bytes(angle, heap)?))
}

// Also used for closed sources in a coherent body. The angle and its
// source stack are admitted separately before this replay.
pub(in crate::ssa) fn replay_bytes(angle: &Angle, heap: usize) -> Result<usize, SemanticError> {
	let replay = if angle.is_exact() { 256 * 1024 } else { 0 };
	sum([replay, bytes::<[u8; 4]>(heap)?])
}

impl Captures {
	// Keep the per-Arc charges identical for verification and live publications.
	pub(crate) fn scalar_storage(&self) -> Result<usize, SemanticError> {
		sum([bytes::<usize>(2)?, size_of_val(self.scalars.as_ref())])
	}

	pub(crate) fn quantum_index_storage(&self) -> Result<usize, SemanticError> {
		sum([
			bytes::<usize>(2)?,
			tree::<QuantumPayload>(self.quantum.len())?,
		])
	}
}

impl QuantumPayload {
	pub(crate) fn capture_storage(&self) -> Result<(usize, usize), SemanticError> {
		let (handles, data) = match self {
			Self::Matrix { control_states, .. } => (1, control_states.len()),
			Self::Channel(channel) => (channel.operators().len(), size_of_val(channel.operators())),
		};
		Ok((handles, sum([bytes::<usize>(2)?, data])?))
	}
}

pub(super) fn retained(
	bank: &Captures,
	limit: usize,
	span: impl Fn(usize) -> Option<crate::SourceSpan>,
) -> Result<usize, SemanticError> {
	// Each immutable component owns its own header and backing storage.
	let mut count = 0;
	let mut metadata = sum([
		bank.scalar_storage()?,
		bank.quantum_index_storage()?,
		bytes::<usize>(2)?,
		tree::<Angle>(bank.exact.len())?,
	])?;
	for payload in bank.quantum.values() {
		let (handles, storage) = payload.capture_storage()?;
		count = sum([count, handles])?;
		metadata = sum([metadata, storage])?;
	}
	let mut peak = 0;
	let mut largest = None;
	for (&index, angle) in bank.exact.iter() {
		let (total, replay) =
			angle_storage(angle, metadata, limit).map_err(|error| error.at(span(index)))?;
		metadata = total;
		if replay > peak {
			peak = replay;
			largest = Some(index);
		}
	}
	// A compact scratch key per handle, regardless of the largest capture
	// index. Keep inputs alive throughout the walk. Sorting needs no heap.
	let scratch = bytes::<MatrixStorage>(count)?;
	admit(metadata, scratch, limit)?;
	let mut keys = super::super::reserve(count)?;
	for payload in bank.quantum.values() {
		match payload {
			QuantumPayload::Matrix { matrix, .. } => keys.push(matrix.storage()),
			QuantumPayload::Channel(channel) => {
				keys.extend(channel.operators().iter().map(NumericalOperator::storage));
			}
		}
	}
	keys.sort_unstable();
	keys.dedup();
	let retained = keys
		.iter()
		.try_fold(metadata, |total, key| sum([total, key.bytes()]))?;
	admit(retained, scratch, limit)?;
	drop(keys);
	admit(retained, peak, limit).map_err(|error| error.at(largest.and_then(span)))?;
	Ok(retained)
}

pub(super) fn gram_policy(
	matrix: &NumericalOperator,
	retained: usize,
	limit: usize,
) -> Result<MatrixPolicy, SemanticError> {
	// check_unitary counts its input as well. The input is already live in
	// the bank. Only the padded Gram allocation increases peak storage.
	let padded = matrix.bytes();
	admit(retained, padded, limit)?;
	Ok(MatrixPolicy {
		max_bytes: sum([padded, padded])?,
	})
}
