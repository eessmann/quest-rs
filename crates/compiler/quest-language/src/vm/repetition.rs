//! Resolve an effectful caller's power once on the chosen path.
use super::RuntimeCause;
use crate::{
	classical::ScalarValue,
	ssa::{CallModifiers, PowerFactor, Repetition, ValueId},
};
use std::num::NonZeroUsize;

/// The direction and count for this visit to the instruction. Resolution
/// belongs at the operation's power checkpoint, even on a checked take.
/// Keep this value until the bounds and caller checks have completed.
#[derive(Clone, Copy)]
pub struct BoundPower {
	adjoint: bool,
	count: usize,
}

impl BoundPower {
	// Two native words in a checked group. The direction distinguishes
	// an unresolved group from either direction of a resolved zero.
	pub(super) const fn record(self) -> (usize, usize) {
		(if self.adjoint { 2 } else { 1 }, self.count)
	}
	pub(super) const fn from_record(direction: usize, count: usize) -> Option<Self> {
		match direction {
			1 => Some(Self {
				adjoint: false,
				count,
			}),
			2 => Some(Self {
				adjoint: true,
				count,
			}),
			_ => None,
		}
	}

	pub(super) const fn fixed(count: crate::ssa::RepeatCount, adjoint: bool) -> Self {
		Self {
			adjoint,
			count: count.get(),
		}
	}

	pub(super) const fn adjoint(self) -> bool {
		self.adjoint
	}

	pub(super) const fn count(self) -> usize {
		self.count
	}

	pub(crate) fn bind<E>(
		modifiers: &CallModifiers<Repetition>,
		mut read: impl FnMut(ValueId) -> Result<ScalarValue, RuntimeCause<E>>,
	) -> Result<Self, RuntimeCause<E>> {
		let mut adjoint = modifiers.adjoint;
		let count = match &modifiers.repeat {
			Repetition::Fixed(count) => count.get(),
			Repetition::Loop(factors) => {
				let mut product = 1_i128;
				for factor in factors {
					let value = match factor {
						PowerFactor::Known(n) => *n,
						PowerFactor::Value(id) => {
							read(*id)?.to_i128().map_err(RuntimeCause::Value)?
						}
					};
					product = product.checked_mul(value).ok_or(RuntimeCause::StepLimit)?;
				}
				adjoint ^= product < 0;
				usize::try_from(product.unsigned_abs()).map_err(|_| RuntimeCause::StepLimit)?
			}
		};
		Ok(Self { adjoint, count })
	}

	/// Check after bounds and before alias. Each lane costs one dispatch.
	pub(crate) fn builtin<E>(
		self,
		width: NonZeroUsize,
		remaining: usize,
	) -> Result<Broadcast, RuntimeCause<E>> {
		self.admit(width, width.get(), remaining, false)
	}

	/// Bind every lane in source order before calling this, even at zero.
	/// Replay charges the whole bound sequence and reverses the lanes of
	/// an adjointed call. An empty sequence has no replay loop to execute.
	pub(crate) fn call<E>(
		self,
		width: NonZeroUsize,
		dispatches_per_broadcast: usize,
		remaining: usize,
	) -> Result<Broadcast, RuntimeCause<E>> {
		self.admit(width, dispatches_per_broadcast, remaining, true)
	}

	fn admit<E>(
		self,
		width: NonZeroUsize,
		work: usize,
		remaining: usize,
		reverse_lanes: bool,
	) -> Result<Broadcast, RuntimeCause<E>> {
		let steps = work
			.checked_mul(self.count)
			.filter(|&n| n <= remaining)
			.ok_or(RuntimeCause::StepLimit)?;
		Ok(Broadcast {
			steps,
			order: self.order(width, work != 0, reverse_lanes),
		})
	}

	// A checked closed invocation already paid for its dispatches. Recreate
	// only the lane order for these actual operands and this visit's power.
	pub(super) const fn order(
		self,
		width: NonZeroUsize,
		nonempty: bool,
		reverse: bool,
	) -> LaneOrder {
		LaneOrder {
			width,
			count: if nonempty { self.count } else { 0 },
			adjoint: self.adjoint,
			reverse_lanes: reverse && self.adjoint,
		}
	}
}

/// Debit the admitted steps once before the first effect. The iterator
/// then needs only the current repetition and lane, with no expansion.
#[derive(Clone, Copy)]
pub struct Broadcast {
	steps: usize,
	pub(super) order: LaneOrder,
}

#[derive(Clone, Copy)]
pub(super) struct LaneOrder {
	width: NonZeroUsize,
	count: usize,
	adjoint: bool,
	reverse_lanes: bool,
}

impl Broadcast {
	pub(crate) const fn steps(&self) -> usize {
		self.steps
	}

	pub(crate) fn lanes(self) -> impl Iterator<Item = (usize, bool)> {
		self.order.lanes()
	}
}

impl LaneOrder {
	pub(super) fn lanes(self) -> impl Iterator<Item = (usize, bool)> {
		self.ordered_lanes(self.count)
	}
	/// A one-lane broadcast keeps the same actual wires on every visit.
	/// Wider broadcasts must finish each full sequence before repeating.
	pub(super) fn lane_runs(self) -> impl Iterator<Item = (usize, bool, usize)> {
		let (passes, visits) = if self.width.get() == 1 {
			(self.count.min(1), self.count)
		} else {
			(self.count, 1)
		};
		self.ordered_lanes(passes)
			.map(move |(lane, adjoint)| (lane, adjoint, visits))
	}

	fn ordered_lanes(self, passes: usize) -> impl Iterator<Item = (usize, bool)> {
		let mut lanes = std::iter::repeat_n(0..self.width.get(), passes).flatten();
		std::iter::from_fn(move || {
			let lane = if self.reverse_lanes {
				lanes.next_back()
			} else {
				lanes.next()
			};
			lane.map(|index| (index, self.adjoint))
		})
	}
}
