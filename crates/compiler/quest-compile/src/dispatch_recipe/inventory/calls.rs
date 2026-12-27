//! A pending key has every use by the time it is visited. Verified call
//! depth strictly decreases along each edge, even across shared subgraphs.
use super::{
	ControlState, Error, GateAction, GateRecipe, InventoryWalker, MatrixRecipe, Result, times,
};
use crate::BoundGate;
use quest_language::{
	GateKind,
	routine::{
		Invocation,
		inspect::{
			self, RoutineDefinition as Definition,
			profile::{self, Child, Signs, Step},
		},
	},
	ssa::{RoutineId, SnapshotId},
};
use std::{cmp::Reverse, collections::BTreeMap};

type Key = (Reverse<usize>, (SnapshotId, RoutineId), Vec<bool>);
type Uses<'a> = (Definition<'a>, usize);

#[derive(Default)]
pub(super) struct Pending<'a> {
	entries: BTreeMap<Key, Uses<'a>>,
	profiles: usize,
	tree: usize,
	live_signs: usize,
	reserved: usize,
}

impl<'a> InventoryWalker<'a> {
	pub(super) fn root(&mut self, call: &'a Invocation) -> Result<()> {
		self.charge_work(1)?;
		if call.repeat().get() == 0 {
			return Ok(());
		}
		let count = call.controls().len();
		if count.saturating_add(call.targets().len()) > self.width {
			return Err(Error::Budget("routine width"));
		}
		self.enqueue(
			inspect::invocation(call),
			count,
			call.controls()
				.iter()
				.map(|c| c.state() == ControlState::One),
			call.repeat().get(),
		)
	}

	// A drained tree may keep its root. Reserve the largest tree and all
	// live signs including the popped parent and the overlapping lookup key.
	fn reserve_pending(&mut self, signs: usize) -> Result<()> {
		let required = self
			.calls
			.tree
			.checked_add(self.calls.live_signs)
			.and_then(|n| n.checked_add(signs))
			.ok_or(Error::StorageLimit)?;
		let extra = required.saturating_sub(self.calls.reserved);
		if extra > 0 {
			self.check_scratch(extra)?;
			if let Some((ledger, lease)) = &mut self.meter {
				ledger.extend(
					lease,
					u64::try_from(extra).map_err(|_| Error::StorageLimit)?,
				)?;
			}
			self.storage_bytes = self
				.storage_bytes
				.checked_add(extra)
				.ok_or(Error::StorageLimit)?;
			self.calls.reserved = required;
		}
		Ok(())
	}

	fn enqueue(
		&mut self,
		definition: Definition<'a>,
		count: usize,
		values: impl Iterator<Item = bool>,
		uses: usize,
	) -> Result<()> {
		let next = self
			.calls
			.entries
			.len()
			.checked_add(1)
			.ok_or(Error::StorageLimit)?;
		let comparisons = usize::try_from(next.ilog2())
			.map_err(|_| Error::WorkLimit)?
			.saturating_add(2)
			.saturating_mul(4);
		self.charge_work(times(comparisons, count.saturating_add(1))?)?;
		self.reserve_pending(count)?;
		let mut signs = Vec::new();
		signs
			.try_reserve_exact(count)
			.map_err(|_| Error::StorageLimit)?;
		signs.extend(values);
		let key = (
			Reverse(definition.call_frames()),
			definition.identity(),
			signs,
		);
		if let Some((_, total)) = self.calls.entries.get_mut(&key) {
			*total = total
				.checked_add(uses)
				.ok_or(Error::Budget("dispatch count overflow"))?;
			return Ok(());
		}
		self.calls.profiles = self
			.calls
			.profiles
			.checked_add(1)
			.filter(|&n| n <= self.limits.profiles)
			.ok_or(Error::Budget("dispatch recipe profiles"))?;
		// One full root plus a node for every five keys, including child pointers.
		let node = size_of::<[(Key, Uses<'_>); 11]>().saturating_add(size_of::<[usize; 16]>());
		self.calls.tree = self
			.calls
			.tree
			.max(times(node, (next / 5).saturating_add(1))?);
		self.calls.live_signs = self
			.calls
			.live_signs
			.checked_add(key.2.capacity())
			.ok_or(Error::StorageLimit)?;
		self.reserve_pending(0)?;
		self.calls.entries.insert(key, (definition, uses));
		Ok(())
	}

	pub(super) fn drain_calls(&mut self) -> Result<()> {
		while let Some(((_, _, signs), (definition, uses))) = self.calls.entries.pop_first() {
			self.visit(definition, &signs, uses)?;
			self.calls.live_signs = self
				.calls
				.live_signs
				.checked_sub(signs.capacity())
				.ok_or(Error::StorageLimit)?;
		}
		Ok(())
	}

	fn visit(&mut self, definition: Definition<'a>, inherited: &[bool], uses: usize) -> Result<()> {
		for (position, item) in definition.body().instructions.iter().enumerate() {
			self.charge_work(1)?;
			let count = times(uses, item.modifiers.repeat.get())?;
			let child = |this: &mut Self, ordinal, entry: Child<'_>| {
				let nested = definition
					.child_at(position, ordinal)
					.ok_or(Error::InvalidId)?;
				this.enqueue(
					nested,
					entry.signs.count(),
					entry.signs.values(),
					times(count, entry.visits)?,
				)
			};
			match profile::step(item, inherited) {
				Step::Skip => {}
				Step::Call(entry) => child(self, 0, entry)?,
				Step::Pair([first, second]) => {
					child(self, 0, first)?;
					child(self, 1, second)?;
				}
				Step::Matrix(key, signs) => {
					let matrix = definition.matrix(key).ok_or(Error::InvalidId)?;
					self.charge_work(signs.count())?;
					let scratch = times(signs.count(), 2)?;
					let _storage = self.scratch(scratch, 0)?;
					let mut controls = Vec::new();
					controls
						.try_reserve_exact(signs.count())
						.map_err(|_| Error::StorageLimit)?;
					controls.extend(signs.values());
					self.matrix(MatrixRecipe::new(matrix, &controls)?, scratch, count)?;
				}
				Step::Gate(kind, _, signs) => self.gate_shape(kind, signs, count)?,
			}
		}
		for term in &definition.body().phase {
			self.charge_work(1)?;
			if term.repeat.get() != 0 {
				self.gate_shape(
					GateKind::GlobalPhase,
					Signs::new(inherited, &[]),
					times(uses, term.repeat.get())?,
				)?;
			}
		}
		Ok(())
	}

	fn gate_shape(&mut self, kind: GateKind, signs: Signs<'_>, count: usize) -> Result<()> {
		let definition = kind.definition();
		self.charge_work(signs.count())?;
		let zeros = signs.values().filter(|&one| !one).count();
		let controlled = signs.count() != 0 || definition.intrinsic_controls != 0;
		// Every angle and both directions of a kind have identical dispatch
		// counts and arithmetic. Use its decomposition only for those counts.
		let shape = if kind == GateKind::GlobalPhase {
			GateAction::GlobalPhase(0.0)
		} else {
			let params = [0.0; 3]
				.get(..definition.parameter_count)
				.ok_or(Error::InvalidId)?;
			GateAction::Gate(BoundGate::from_kind(kind, params)?)
		};
		self.gate_cost(&GateRecipe::lower(shape, zeros)?, controlled, count)
	}
}
