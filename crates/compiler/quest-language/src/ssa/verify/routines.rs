//! Only this boundary can issue the immutable result of routine verification.
mod graph;
use super::{Owner, coherent, control_flow, resources};
use crate::{
	KrausChannel, NumericalOperator,
	diagnostic::ResourceKind,
	semantic::{CompileLimits, SemanticError, retained::sum},
	ssa::{
		Block, BlockHandle, BlockId, CallModifiers, Captures, ProgramId, Repetition, RoutineId,
		RoutineProgram, SnapshotId,
		routine::captures::{self, BoundCandidate},
	},
};
use std::sync::Arc;

/// An immutable publication of the checked table and the actual values it uses.
/// A clone shares the snapshot. Rebinding or editing requires fresh verification.
#[derive(Debug, Clone)]
pub struct VerifiedRoutineProgram(Arc<Publication>);

#[derive(Debug)]
struct Publication {
	bound: BoundCandidate,
	snapshot: SnapshotId,
	retained_bytes: usize,
	graph: graph::CheckedGraph,
	wires: coherent::WireSlots,
	requirements: RoutineRequirements,
}

/// Optional backend handlers required by this publication's entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RoutineRequirements {
	matrix: bool,
	channel: bool,
}
impl RoutineRequirements {
	#[must_use]
	pub const fn matrix(self) -> bool {
		self.matrix
	}
	#[must_use]
	pub const fn channel(self) -> bool {
		self.channel
	}
}

impl RoutineProgram {
	/// Independently check this candidate without external captures.
	///
	/// # Errors
	/// Rejects missing captures, malformed definitions and exhausted limits.
	pub fn verify(self, limits: CompileLimits) -> Result<VerifiedRoutineProgram, SemanticError> {
		self.publish(None, limits).map(|(owner, _)| owner)
	}

	/// Check all definitions against the supplied scalar, angle and quantum values.
	///
	/// # Errors
	/// Rejects invalid uses, mismatched captures and exhausted limits.
	pub fn verify_with_captures(
		self,
		captures: Captures,
		limits: CompileLimits,
	) -> Result<VerifiedRoutineProgram, SemanticError> {
		self.publish(Some(captures), limits).map(|(owner, _)| owner)
	}

	pub(in crate::ssa) fn publish(
		self,
		supplied: Option<Captures>,
		limits: CompileLimits,
	) -> Result<(VerifiedRoutineProgram, usize), SemanticError> {
		let mut admission = resources::admit(&RoutineId::tables(&self), limits)?;
		// Table admission includes the candidate. Add the rest of the
		// publication, the Arc header and the caller's shared handle.
		let extra = sum([
			const { size_of::<Publication>() - size_of::<Self>() },
			size_of::<[usize; 2]>(),
			size_of::<VerifiedRoutineProgram>(),
		])?;
		let remaining = &mut admission.remaining;
		remaining.storage_bytes =
			resources::charge(ResourceKind::StorageBytes, extra, remaining.storage_bytes)?;
		let captures = if let Some(bank) = supplied {
			bank
		} else {
			resources::charge(
				ResourceKind::StorageBytes,
				captures::EMPTY_BYTES,
				remaining.storage_bytes,
			)?;
			Captures::default()
		};
		for (&index, angle) in captures.exact.iter() {
			resources::angle_nodes(angle)
				.and_then(|nodes| resources::work(nodes, remaining))
				.map_err(|error| error.at(captures::scalar_span(&self, index)))?;
		}
		let uses = admission.matrix_uses;
		// Input and Gram need at least 32 bytes per entry together.
		// Cap the derived ceiling at the largest representable work budget.
		// Binding checks every actual product and cumulative debit exactly.
		let dimension = (remaining.storage_bytes / 32).isqrt();
		let matrix_work = dimension
			.saturating_pow(3)
			.saturating_mul(16)
			.saturating_mul(uses);
		let bound = captures::bind(self, captures, *remaining, matrix_work)?;
		remaining.storage_bytes = resources::charge(
			ResourceKind::StorageBytes,
			bound.capture_bytes(),
			remaining.storage_bytes,
		)?;
		// Borrow the exact candidate owned by this binding through every
		// independent check. Only the final publication can leave this module.
		let base = sum([extra, admission.retained, bound.capture_bytes()])?;
		let control_flow = control_flow::<RoutineId>(bound.program(), &admission)?;
		let (local, wires) = coherent::verify(control_flow)?;
		// Graph construction and traversal were charged in table admission.
		let nodes = local.remaining.nodes;
		let graph = graph::verify(local)?;
		let retained_bytes = sum([base, graph.heap()?, wires.heap()?])?;
		resources::charge(
			ResourceKind::StorageBytes,
			retained_bytes,
			limits.storage_bytes,
		)?;
		let requirements = RoutineRequirements {
			matrix: bound
				.matrices()
				.any(|(key, _, _)| graph.payloads.contains(&key)),
			channel: bound
				.channels()
				.any(|(key, _)| graph.payloads.contains(&key)),
		};
		Ok((
			VerifiedRoutineProgram(Arc::new(Publication {
				bound,
				snapshot: SnapshotId(ProgramId::fresh()?),
				retained_bytes,
				graph,
				wires,
				requirements,
			})),
			nodes,
		))
	}
}

impl VerifiedRoutineProgram {
	// Reuse a checked publication only if the caller could still admit its
	// table and call graph under the requested output limits.
	/// # Errors
	/// Rejects a publication exceeding the requested compile limits.
	#[doc(hidden)]
	pub fn admit_unchanged(&self, limits: CompileLimits) -> Result<(), SemanticError> {
		self.remaining_after_admission(limits).map(drop)
	}

	/// Preserve cumulative work when the same request goes on to save
	/// the checked table. Scratch expires at the end of this admission.
	pub(crate) fn remaining_after_admission(
		&self,
		limits: CompileLimits,
	) -> Result<usize, SemanticError> {
		let admission = resources::admit(&RoutineId::tables(self.program()), limits)?;
		resources::charge(
			ResourceKind::StorageBytes,
			self.capture_bytes(),
			admission.remaining.storage_bytes,
		)?;
		let depth = self
			.0
			.graph
			.effects
			.iter()
			.map(|effect| effect.frames)
			.max()
			.unwrap_or_default();
		resources::charge(ResourceKind::CallFrames, depth, limits.call_depth)?;
		Ok(admission.remaining.nodes)
	}

	/// Storage for one publication, including the capture bank and retained proofs.
	#[must_use]
	pub fn retained_bytes(&self) -> usize {
		self.0.retained_bytes
	}

	/// Borrow the verified definitions. A cloned candidate has no verification rights.
	#[must_use]
	pub fn program(&self) -> &RoutineProgram {
		self.0.bound.program()
	}

	/// Immutable captures bound to this snapshot. Run inputs stay separate.
	#[must_use]
	pub fn captures(&self) -> &Captures {
		self.0.bound.captures()
	}

	#[must_use]
	pub fn requirements(&self) -> RoutineRequirements {
		self.0.requirements
	}

	/// Bind a local position to this immutable snapshot before editing.
	#[doc(hidden)]
	#[must_use]
	pub fn block_handle(&self, block: BlockId) -> Option<BlockHandle> {
		let handle = BlockHandle {
			snapshot: self.snapshot(),
			block,
		};
		self.block(handle).map(|_| handle)
	}

	#[doc(hidden)]
	#[must_use]
	pub fn block(
		&self,
		handle: BlockHandle,
	) -> Option<&Block<RoutineId, CallModifiers<Repetition>>> {
		if handle.snapshot() != self.snapshot() {
			return None;
		}
		self.program()
			.blocks
			.get(handle.id().index())
			.filter(|block| block.id == handle.id())
	}

	/// Is this block live from the entry of this exact checked execution?
	#[doc(hidden)]
	#[must_use]
	pub fn reachable(&self, handle: BlockHandle) -> bool {
		self.block(handle).is_some()
			&& self.0.graph.live_blocks.get(handle.id().index()) == Some(&true)
	}

	/// This whole bank can be shared when an edit preserves capture keys.
	#[doc(hidden)]
	#[must_use]
	pub fn capture_bytes(&self) -> usize {
		self.0.bound.capture_bytes()
	}

	/// Reachable blocks in table order, accounting for both local edges
	/// and whether the owning routine can run from this entry.
	pub(crate) fn reachable_blocks(
		&self,
	) -> impl Iterator<Item = &Block<RoutineId, CallModifiers<Repetition>>> + Clone {
		self.program()
			.blocks
			.iter()
			.zip(&self.0.graph.live_blocks)
			.filter_map(|(block, &live)| live.then_some(block))
	}

	/// Reachable capture keys, matrices and their ordered raw control signs.
	pub fn reachable_matrices(&self) -> impl Iterator<Item = (usize, &NumericalOperator, &[bool])> {
		self.0
			.bound
			.matrices()
			.filter(|(key, _, _)| self.0.graph.payloads.contains(key))
	}

	/// Reachable capture keys and the checked channels retained by the owner.
	pub fn reachable_channels(&self) -> impl Iterator<Item = (usize, &KrausChannel)> {
		self.0
			.bound
			.channels()
			.filter(|(key, _)| self.0.graph.payloads.contains(key))
	}

	#[must_use]
	pub fn reachable_reset(&self) -> bool {
		self.0.graph.reset
	}

	/// The positive invocation which defines this procedure result.
	#[must_use]
	pub fn last_invocation(&self, result: crate::ssa::ValueId) -> Option<std::num::NonZeroUsize> {
		self.0.graph.last_invocations.get(&result).copied()
	}

	/// True if any call to this definition needs the caller's order token,
	/// even when the count is zero. Local references can require it too.
	#[doc(hidden)]
	#[must_use]
	pub fn requires_order(&self, routine: RoutineId) -> Option<bool> {
		self.program().routine(routine)?;
		self.0.graph.effects.get(routine.index()).map(|e| e.ordered)
	}

	/// Fixed zero invocations still check bindings, but never dispatch.
	pub(crate) fn coherent_matrix(&self, routine: RoutineId) -> Option<bool> {
		self.program().routine(routine)?;
		self.0.graph.effects.get(routine.index()).map(|e| e.matrix)
	}

	/// Formal qubit slots followed by each instruction's operand slots.
	pub(crate) fn coherent_slots(&self, routine: RoutineId) -> Option<&[usize]> {
		self.program().routine(routine)?;
		self.0.wires.0.get(routine.index()).map(Vec::as_slice)
	}

	/// Maximum frame count including this entry. Inactive calls count.
	#[must_use]
	pub fn call_frames(&self, routine: RoutineId) -> Option<usize> {
		self.program().routine(routine)?;
		self.0.graph.effects.get(routine.index()).map(|e| e.frames)
	}

	#[must_use]
	pub fn snapshot(&self) -> SnapshotId {
		self.0.snapshot
	}
}
