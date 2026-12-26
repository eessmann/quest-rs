//! Portable counts for verified SSA. The memory token orders execution, including
//! seeded sampling. It is not a physical dependency between disjoint wires.
#[cfg(test)]
mod linear;
use super::{CliffordCost, CostLabel, PortableObjective, PortableScore};
use crate::{BudgetCategory, BudgetLease, BudgetLedger, Error, Program, Result, Verified};
use quest_language::{
	GateKind,
	classical::{ScalarType, ScalarValue},
	ssa::{
		Block, BlockId, GateModifier, InstructionKind, Interface, Place, Slot, SlotId, Terminator,
		Type, ValueId,
	},
};
use std::collections::BTreeMap;

fn count(value: usize) -> Result<u64> {
	u64::try_from(value).map_err(|_| Error::Budget("portable score"))
}

fn add(a: u64, b: u64) -> Result<u64> {
	a.checked_add(b).ok_or(Error::Budget("portable score"))
}

#[derive(Clone, Copy, Default)]
struct Depths {
	all: u64,
	t: u64,
}

impl Depths {
	fn merge(self, other: Self) -> Self {
		Self {
			all: self.all.max(other.all),
			t: self.t.max(other.t),
		}
	}
}

#[derive(Default)]
struct Paths {
	wires: BTreeMap<(SlotId, usize), Depths>,
	maximum: Depths,
	wired: Depths,
	barrier: Depths,
}

impl Paths {
	// Every nonempty operation touches a qubit. Join those paths and
	// carry the barrier to future uses, including untouched register lanes.
	fn barrier(&mut self) -> Result<()> {
		self.wired.all = add(self.wired.all, 1)?;
		self.barrier = self.wired;
		self.maximum = self.maximum.merge(self.barrier);
		Ok(())
	}

	fn apply(
		&mut self,
		wires: impl Iterator<Item = (SlotId, usize)> + Clone,
		is_t: bool,
	) -> Result<()> {
		let has_wires = wires.clone().next().is_some();
		let start = if has_wires {
			self.barrier
		} else {
			Depths::default()
		};
		let previous = wires
			.clone()
			.filter_map(|wire| self.wires.get(&wire).copied())
			.fold(start, Depths::merge);
		let end = Depths {
			all: add(previous.all, 1)?,
			t: add(previous.t, u64::from(is_t))?,
		};
		for wire in wires {
			self.wires.insert(wire, end);
		}
		if has_wires {
			self.wired = self.wired.merge(end);
		}
		self.maximum = self.maximum.merge(end);
		Ok(())
	}
}

#[derive(Default, Clone, Copy)]
struct Counts {
	operations: u64,
	t: u64,
	multi: u64,
}

impl Counts {
	fn merge(self, other: Self) -> Self {
		Self {
			operations: self.operations.max(other.operations),
			t: self.t.max(other.t),
			multi: self.multi.max(other.multi),
		}
	}
}

/// A branch takes a maximum per count. A back edge prevents a topological
/// visit, so the loop is never priced as one execution of its body.
fn schedule<B>(
	entry: BlockId,
	blocks: &[B],
	terminator: impl Fn(&B) -> Option<&Terminator>,
) -> Result<Option<Vec<&B>>> {
	let mut order = Vec::with_capacity(blocks.len());
	let mut stack = Vec::with_capacity(
		blocks
			.len()
			.checked_mul(2)
			.and_then(|n| n.checked_add(1))
			.ok_or(Error::StorageLimit)?,
	);
	let mut active = vec![None; blocks.len()];
	stack.push((entry, false));
	while let Some((id, finish)) = stack.pop() {
		let block = blocks.get(id.index()).ok_or(Error::InvalidId)?;
		let state = active.get_mut(id.index()).ok_or(Error::InvalidId)?;
		if finish {
			*state = Some(false);
			order.push(block);
		} else {
			match state {
				Some(true) => return Ok(None),
				Some(false) => continue,
				None => *state = Some(true),
			}
			stack.push((id, true));
			for edge in terminator(block).ok_or(Error::InvalidId)?.edges() {
				stack.push((edge.target, false));
			}
		}
	}
	order.reverse();
	Ok(Some(order))
}

struct Layout<'a> {
	slots: &'a [Slot],
	constants: BTreeMap<ValueId, ScalarValue>,
}

impl Layout<'_> {
	fn width(&self, place: &Place) -> usize {
		match self.slots.get(place.slot.index()).map(|slot| &slot.ty) {
			Some(Type::Qubit(width)) if place.indices.is_empty() => *width,
			_ => 1,
		}
	}

	fn location(&self, place: &Place, lane: usize) -> Option<(SlotId, usize)> {
		let slot = self.slots.get(place.slot.index())?;
		let width = match slot.ty {
			Type::Qubit(width) => width,
			Type::Scalar(ScalarType::Bit(width)) => usize::from(width.value()),
			_ => return None,
		};
		let index = match place.indices.as_slice() {
			[] if width == 1 => 0,
			[] => lane,
			[index] => self.constants.get(index)?.to_index(width).ok()?,
			_ => return None,
		};
		Some((place.slot, index))
	}
}

struct Walk<'a> {
	layout: Layout<'a>,
	paths: Option<Paths>,
	measured: bool,
	unassigned_measurements: usize,
	ledger: &'a BudgetLedger,
	scratch: BudgetLease,
}

impl Walk<'_> {
	/// Gates broadcast scalar operands across register lanes. A barrier or
	/// payload instead joins every addressed wire in one operation.
	fn apply(
		&mut self,
		operands: &[Place],
		destination: Option<&Place>,
		lanes: usize,
		joint: bool,
		is_t: bool,
	) -> Result<()> {
		let Some(paths) = &mut self.paths else {
			return Ok(());
		};
		let layout = &self.layout;
		let locations = operands.iter().chain(destination);
		if locations
			.clone()
			.any(|place| layout.location(place, 0).is_none())
		{
			self.paths = None;
			return Ok(());
		}
		let visits = if joint {
			operands
				.iter()
				.try_fold(0, |sum, place| add(sum, count(layout.width(place))?))?
		} else {
			count(lanes)?
				.checked_mul(add(
					count(operands.len().max(1))?,
					u64::from(destination.is_some()),
				)?)
				.ok_or(Error::WorkLimit)?
		};
		// Allow a full B-tree node for every wire or bit visit before expanding
		// lanes. A repeated scalar wire shares its prior depth with later lanes.
		self.ledger
			.charge_work(visits.checked_mul(64).ok_or(Error::WorkLimit)?)?;
		self.ledger.extend(
			&mut self.scratch,
			visits.checked_mul(640).ok_or(Error::StorageLimit)?,
		)?;
		if joint {
			let wires = operands.iter().flat_map(|place| {
				(0..layout.width(place)).filter_map(move |i| layout.location(place, i))
			});
			paths.apply(wires, false)?;
		} else {
			for lane in 0..lanes {
				paths.apply(
					locations
						.clone()
						.filter_map(|place| layout.location(place, lane)),
					is_t,
				)?;
			}
		}
		Ok(())
	}

	fn block(&mut self, block: &Block, mut counts: Counts) -> Result<Option<Counts>> {
		let mut items = block.instructions.iter().peekable();
		while let Some(item) = items.next() {
			let mut destination = None;
			let (operands, is_t, joint) = match &item.kind {
				InstructionKind::Call { .. } => return Ok(None),
				InstructionKind::Gate {
					gate,
					operands,
					arguments,
					modifiers,
					..
				} => {
					if modifiers
						.iter()
						.any(|m| matches!(m, GateModifier::Power(_)))
					{
						return Ok(None);
					}
					// A gate parameter can carry a measurement dependency between
					// disjoint wires. Only publish depths we can establish.
					if self.measured
						&& arguments
							.iter()
							.any(|id| !self.layout.constants.contains_key(id))
					{
						self.paths = None;
					}
					(
						operands.as_slice(),
						matches!(gate, GateKind::T | GateKind::Tdg),
						false,
					)
				}
				InstructionKind::Measure { place, .. } => {
					self.measured = true;
					// A direct measurement store shares the operation's layer.
					// Both its qubit and its destination bit carry the result.
					if let Some(InstructionKind::Store { place, value, .. }) =
						items.peek().map(|next| &next.kind)
						&& item
							.results
							.first()
							.is_some_and(|result| result.id == *value)
					{
						destination = Some(place);
						items.next();
					} else {
						self.unassigned_measurements =
							self.unassigned_measurements.saturating_add(1);
					}
					(std::slice::from_ref(place), false, false)
				}
				InstructionKind::Reset { place, .. } => (std::slice::from_ref(place), false, false),
				InstructionKind::Store { value, .. }
					if self.measured && !self.layout.constants.contains_key(value) =>
				{
					// An indirect store may carry an earlier measurement result.
					self.paths = None;
					continue;
				}
				InstructionKind::Barrier { places, .. } if places.is_empty() => {
					if let Some(paths) = &mut self.paths {
						paths.barrier()?;
					}
					counts.operations = add(counts.operations, 1)?;
					continue;
				}
				InstructionKind::Barrier { places, .. }
				| InstructionKind::Payload { places, .. } => (places.as_slice(), false, true),
				_ => continue,
			};
			let lanes = if joint {
				1
			} else {
				operands
					.iter()
					.map(|place| self.layout.width(place))
					.max()
					.unwrap_or(1)
			};
			let n = count(lanes)?;
			if is_t {
				counts.t = add(counts.t, n)?;
			}
			if !joint && operands.len() >= 2 {
				counts.multi = add(counts.multi, n)?;
			}
			counts.operations = add(counts.operations, n)?;
			self.apply(operands, destination, lanes, joint, is_t)?;
		}
		Ok(Some(counts))
	}
}

fn project(
	objective: PortableObjective,
	counts: Option<Counts>,
	branch: bool,
	depths: Option<Depths>,
) -> PortableScore {
	use CostLabel::{Exact, Unknown, UpperBound};
	let label = if branch { UpperBound } else { Exact };
	let dependency_depth = depths.map_or(Unknown, |d| Exact(d.all));
	let operations = counts.map_or(Unknown, |c| label(c.operations));
	match objective {
		PortableObjective::ExactReduction => PortableScore::ExactReduction {
			operations,
			dependency_depth,
		},
		PortableObjective::CliffordTStructural => PortableScore::CliffordT {
			t_count: counts.map_or(Unknown, |c| label(c.t)),
			t_depth: depths.map_or(Unknown, |d| Exact(d.t)),
			multi_qubit_count: counts.map_or(Unknown, |c| label(c.multi)),
			dependency_depth,
			total_operations: operations,
		},
	}
}

/// An embedded or rewritten source has no occurrence-to-SSA mapping. Wire
/// dependencies can be recovered from operands, sampling order can be ignored,
/// and the remaining reasons require evidence beyond the wire walk.
fn recoverable<'a>(
	origins: Option<impl Iterator<Item = &'a crate::BoundRegion>>,
	ledger: &BudgetLedger,
) -> Result<bool> {
	let Some(origins) = origins else {
		return Ok(false);
	};
	for origin in origins {
		let edges = origin.dependencies();
		ledger.charge_work(add(1, count(edges.len())?)?)?;
		if edges.iter().any(|edge| {
			matches!(
				edge.kind,
				crate::DependencyKind::Classical | crate::DependencyKind::Explicit
			)
		}) {
			return Ok(false);
		}
	}
	Ok(true)
}

pub(super) fn score_verified(
	program: &Program<Verified>,
	objective: PortableObjective,
	ledger: &BudgetLedger,
) -> Result<PortableScore> {
	let ssa = program.ssa();
	// Per block allow for the DFS stack, order, marks and incoming totals.
	let blocks = count(ssa.blocks().len())?;
	let mut scratch = ledger.reserve(
		BudgetCategory::Verification,
		blocks.checked_mul(16).ok_or(Error::WorkLimit)?,
		blocks.checked_mul(192).ok_or(Error::StorageLimit)?,
	)?;
	let entry = ssa
		.regions()
		.get(ssa.program().entry.index())
		.ok_or(Error::InvalidId)?
		.entry;
	let Some(order) = schedule(entry, ssa.blocks(), |b| b.terminator.as_ref())? else {
		return Ok(project(objective, None, false, None));
	};
	let branch = order
		.iter()
		.any(|b| matches!(b.terminator, Some(Terminator::Branch { .. })));
	let instructions = order.iter().flat_map(|block| &block.instructions);
	let size = order
		.iter()
		.try_fold(0, |sum, block| add(sum, count(block.instructions.len())?))?;
	ledger.charge_work(size.checked_mul(64).ok_or(Error::WorkLimit)?)?;
	// Reserve for the constant map before inserting any index definitions.
	let constant_count = count(
		instructions
			.clone()
			.filter(|i| matches!(i.kind, InstructionKind::Constant(_)))
			.count(),
	)?;
	ledger.extend(
		&mut scratch,
		constant_count
			.checked_mul(1024)
			.ok_or(Error::StorageLimit)?,
	)?;
	let constants = instructions
		.filter_map(|item| match (&item.kind, item.results.as_slice()) {
			(InstructionKind::Constant(value), [result]) => Some((result.id, *value)),
			_ => None,
		})
		.collect();
	// A whole, unchanged import still has its complete physical dependency
	// graph. Keep the structured count rules for branches and calls.
	let origin = program.current_finite_origin().filter(|_| !branch);
	let mut walk = Walk {
		layout: Layout {
			slots: ssa.slots(),
			constants,
		},
		paths: (!branch && origin.is_none() && recoverable(program.finite_origins(), ledger)?)
			.then(Paths::default),
		measured: false,
		unassigned_measurements: 0,
		ledger,
		scratch,
	};
	let mut incoming = vec![Counts::default(); ssa.blocks().len()];
	let mut total = Counts::default();
	for block in order {
		let before = *incoming.get(block.id.index()).ok_or(Error::InvalidId)?;
		let Some(after) = walk.block(block, before)? else {
			return Ok(project(objective, None, false, None));
		};
		total = total.merge(after);
		for edge in block.terminator.as_ref().ok_or(Error::InvalidId)?.edges() {
			let next = incoming
				.get_mut(edge.target.index())
				.ok_or(Error::InvalidId)?;
			*next = next.merge(after);
		}
	}
	// Scalar promotion can erase destinations of measurements into initialized
	// locals. With multiple such results, disjoint writes cannot be established.
	if walk.paths.is_some() && walk.unassigned_measurements > 1 {
		ledger.charge_work(count(ssa.slots().len())?)?;
		if ssa.slots().iter().any(|slot| {
			slot.interface == Interface::Local
				&& matches!(slot.ty, Type::Scalar(ScalarType::Bit(_)))
		}) {
			walk.paths = None;
		}
	}
	let depths = finite_depths(origin, walk.paths.map(|p| p.maximum), ledger)?;
	Ok(project(objective, Some(total), branch, depths))
}

fn finite_depths(
	origin: Option<&crate::BoundRegion>,
	inferred: Option<Depths>,
	ledger: &BudgetLedger,
) -> Result<Option<Depths>> {
	Ok(if let Some(region) = origin {
		let cost =
			CliffordCost::from_instructions(region.instructions(), region.dependencies(), ledger)?;
		Some(Depths {
			all: cost.dependency_depth(),
			t: cost.t_depth(),
		})
	} else {
		inferred
	})
}
