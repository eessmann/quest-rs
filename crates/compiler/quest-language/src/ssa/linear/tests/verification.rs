//! Hand-built programs exercise admission without running promotion.
use super::{Ids, Instruction, K, LinearType, Program, ProgramId};
use crate::classical::{ScalarType, ScalarValue};
use crate::semantic::CompileLimits;
use crate::ssa::{Terminator, Type, Value};

use crate::ssa::{Interface, Place, Slot, SlotId};

use crate::ssa::linear::{CallArgument, Check, Order};

use googletest::prelude::*;

mod calls;
mod classical;
mod qubits;

fn entry(program: &mut Program) -> std::io::Result<&mut super::Block> {
	program
		.blocks
		.first_mut()
		.ok_or_else(|| std::io::Error::other("missing entry"))
}

impl Ids {
	fn constant(self, index: usize, value: ScalarValue) -> Instruction {
		Instruction {
			results: vec![Value {
				id: self.value(index),
				ty: Type::Scalar(value.ty()),
			}],
			..self.op(K::Constant(value), &[], vec![])
		}
	}

	fn order(self, input: usize, output: usize) -> Order {
		Order {
			input: self.linear(input),
			output: self.linear(output),
		}
	}
}

#[gtest]
fn verified_snapshots_own_their_handles_and_reject_foreign_blocks() -> Result<()> {
	let ids = Ids(ProgramId::fresh()?);
	let candidate = ids.program(&[], vec![], &[0]);
	let verified = candidate.clone().verify(CompileLimits::default())?;
	let [block] = verified.blocks() else {
		return fail!("missing entry");
	};
	let Some(handle) = verified.block_handle(block.id) else {
		return fail!("missing handle");
	};
	verify_eq!(verified.block(handle), Some(block))?;
	let other = candidate.clone().verify_target(CompileLimits::default())?;
	verify_eq!(other.block(handle), None)?;
	verify_eq!(other.into_unverified(), candidate)?;
	let mut broken = candidate;
	broken
		.blocks
		.first_mut()
		.ok_or_else(|| std::io::Error::other("missing entry"))?
		.id = crate::ssa::BlockId::new(ProgramId::fresh()?, 0);
	verify_true!(broken.verify(CompileLimits::default()).is_err())
}

#[gtest]
fn admission_counts_definitions_and_nested_capacity_before_verifier_work() -> Result<()> {
	use crate::diagnostic::ResourceKind;
	let ids = Ids(ProgramId::fresh()?);
	let candidate = ids.program(&[8], vec![ids.allocate(0, ids.register(1, 8))], &[1, 0]);
	let limits = CompileLimits {
		nodes: 5,
		qubits: 8,
		..CompileLimits::default()
	};
	let checked = candidate.clone().verify(limits)?;
	let retained = checked.retained_bytes()?;
	let mut larger = candidate.clone();
	let [block] = larger.blocks.as_mut_slice() else {
		return fail!("missing entry");
	};
	block.linear_outputs.reserve(128);
	verify_that!(larger.verify(limits)?.retained_bytes()?, gt(retained))?;
	for (resource, short) in [
		(
			ResourceKind::CompileNodes,
			CompileLimits { nodes: 4, ..limits },
		),
		(
			ResourceKind::Qubits,
			CompileLimits {
				qubits: 7,
				..limits
			},
		),
		(
			ResourceKind::CompileSlots,
			CompileLimits { slots: 0, ..limits },
		),
		(
			ResourceKind::CompileBlocks,
			CompileLimits {
				blocks: 0,
				..limits
			},
		),
		(
			ResourceKind::StorageBytes,
			CompileLimits {
				storage_bytes: retained,
				..limits
			},
		),
	] {
		let Err(error) = candidate.clone().verify(short) else {
			return fail!("accepted short {resource:?} budget");
		};
		let Some(usage) = error.resource else {
			return fail!("missing resource");
		};
		verify_eq!(usage.resource, resource)?;
		if resource == ResourceKind::StorageBytes {
			let exact = usize::try_from(usage.requested)?;
			candidate.clone().verify(CompileLimits {
				storage_bytes: exact,
				..limits
			})?;
			verify_true!(
				candidate
					.clone()
					.verify(CompileLimits {
						storage_bytes: exact
							.checked_sub(1)
							.ok_or_else(|| std::io::Error::other("zero bytes"))?,
						..limits
					})
					.is_err()
			)?;
		}
	}
	let huge = ids.program(&[usize::MAX, 1], vec![], &[0]);
	verify_true!(huge.verify(limits).is_err())
}
