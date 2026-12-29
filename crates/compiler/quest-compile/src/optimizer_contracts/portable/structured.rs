//! Portable scores exclude order-token dependencies from physical depth.
mod paths;
#[cfg(test)]
mod tests;
use super::{CliffordCost, CostLabel, PortableObjective, PortableScore};
use crate::{BudgetCategory, BudgetLease, BudgetLedger, Error, Program, Result, Verified};
use paths::Paths;
use quest_language::{
	GateKind,
	classical::{ScalarType, ScalarValue},
	ssa::{
		Block, BlockId, CallModifiers, GateModifier, Instruction, InstructionKind as K, Interface,
		LinearType, Place, RepeatCount, Repetition, Slot, SlotId, Terminator, Type, ValueId,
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
fn schedule<R, M>(entry: BlockId, blocks: &[Block<R, M>]) -> Result<Option<Vec<&Block<R, M>>>> {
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
			for edge in block.terminator.as_ref().ok_or(Error::InvalidId)?.edges() {
				stack.push((edge.target, false));
			}
		}
	}
	order.reverse();
	Ok(Some(order))
}

struct Layout<'a, R> {
	slots: &'a [Slot<R>],
	constants: BTreeMap<ValueId, ScalarValue>,
}

impl<R> Layout<'_, R> {
	fn location(&self, place: &Place, lane: usize) -> Option<(SlotId, usize)> {
		let slot = self.slots.get(place.slot.index())?;
		let width = match slot.ty {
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
	let graph = program.ssa();
	let current = program.current_finite_origin();
	let origins = program.finite_origins();
	let entry = graph
		.regions()
		.get(graph.program().entry.index())
		.ok_or(Error::InvalidId)?
		.entry;
	score_cfg(
		entry,
		graph.blocks(),
		graph.slots(),
		current,
		origins,
		objective,
		ledger,
	)
}

impl crate::structured::storage::Publication<'_> {
	#[cfg_attr(not(test), expect(dead_code, reason = "awaits consuming stage switch"))]
	pub(crate) fn score(
		&self,
		objective: PortableObjective,
		ledger: &BudgetLedger,
	) -> Result<PortableScore> {
		let (graph, entry) = self.cfg();
		score_cfg(
			entry,
			&graph.blocks,
			&graph.slots,
			self.current(),
			self.origins(),
			objective,
			ledger,
		)
	}
}

// Only the form of the power differs across the two verified CFGs.
trait Powers {
	fn visits(&self) -> usize;
	fn single(&self) -> bool;
}

impl Powers for Vec<GateModifier> {
	fn visits(&self) -> usize {
		self.len()
	}
	fn single(&self) -> bool {
		!self.iter().any(|m| matches!(m, GateModifier::Power(_)))
	}
}

impl Powers for CallModifiers<Repetition> {
	fn visits(&self) -> usize {
		self.controls.len().saturating_add(match &self.repeat {
			Repetition::Fixed(_) => 1,
			Repetition::Loop(factors) => factors.len(),
		})
	}
	fn single(&self) -> bool {
		self.repeat == Repetition::Fixed(RepeatCount::ONE)
	}
}

fn score_cfg<'a, R, M: Powers>(
	entry: BlockId,
	blocks: &[Block<R, M>],
	slots: &[Slot<R>],
	current: Option<&crate::BoundRegion>,
	origins: Option<impl Iterator<Item = &'a crate::BoundRegion>>,
	objective: PortableObjective,
	ledger: &BudgetLedger,
) -> Result<PortableScore> {
	let size = count(blocks.len())?;
	let scratch = ledger.reserve(
		BudgetCategory::Verification,
		size.checked_mul(16).ok_or(Error::WorkLimit)?,
		size.checked_mul(192).ok_or(Error::StorageLimit)?,
	)?;
	let Some(order) = schedule(entry, blocks)? else {
		return Ok(project(objective, None, false, None));
	};
	let branch = order
		.iter()
		.any(|block| matches!(block.terminator, Some(Terminator::Branch { .. })));
	let origin = current.filter(|_| !branch);
	let mut walk = Walk {
		measured: false,
		unassigned: 0,
		layout: Layout {
			slots,
			constants: std::collections::BTreeMap::new(),
		},
		paths: (!branch && origin.is_none() && recoverable(origins, ledger)?).then(Paths::default),
		scratch,
		ledger,
	};
	let mut incoming = vec![Counts::default(); blocks.len()];
	let mut total = Counts::default();
	for block in order {
		let before = *incoming.get(block.id.index()).ok_or(Error::InvalidId)?;
		let Some(after) = walk.block(block, before)? else {
			return Ok(project(objective, None, false, None));
		};
		total = total.merge(after);
		for (edge, outputs) in block.successors() {
			let next = incoming
				.get_mut(edge.target.index())
				.ok_or(Error::InvalidId)?;
			*next = next.merge(after);
			if let Some(paths) = &mut walk.paths {
				let target = blocks.get(edge.target.index()).ok_or(Error::InvalidId)?;
				ledger.charge_work(
					count(outputs.len())?
						.checked_mul(64)
						.ok_or(Error::WorkLimit)?,
				)?;
				paths.forward(outputs, &target.linear_arguments)?;
			}
		}
	}
	// Promotion can remove stores to initialized locals, so multiple
	// results without destinations cannot prove disjoint writes.
	if walk.paths.is_some() && walk.unassigned > 1 {
		ledger.charge_work(count(slots.len())?)?;
		if slots.iter().any(|slot| {
			slot.interface == Interface::Local
				&& matches!(slot.ty, Type::Scalar(ScalarType::Bit(_)))
		}) {
			walk.paths = None;
		}
	}
	let depths = finite_depths(origin, walk.paths.map(|p| p.maximum), ledger)?;
	Ok(project(objective, Some(total), branch, depths))
}

struct Walk<'a, R> {
	measured: bool,
	unassigned: usize,
	layout: Layout<'a, R>,
	paths: Option<Paths>,
	ledger: &'a BudgetLedger,
	scratch: BudgetLease,
}

impl<R> Walk<'_, R> {
	fn admit(&mut self, visits: u64, bytes: u64) -> Result<()> {
		if visits == 0 {
			return Ok(());
		}
		self.ledger
			.charge_work(visits.checked_mul(64).ok_or(Error::WorkLimit)?)?;
		if bytes > 0 && self.paths.is_some() {
			self.ledger.extend(
				&mut self.scratch,
				visits.checked_mul(bytes).ok_or(Error::StorageLimit)?,
			)?;
		}
		Ok(())
	}

	fn block<M: Powers>(
		&mut self,
		block: &Block<R, M>,
		mut counts: Counts,
	) -> Result<Option<Counts>> {
		self.admit(count(block.instructions.len())?, 0)?;
		let mut items = block.instructions.iter();
		let mut direct = None;
		while let Some(item) = items.next() {
			let values = add(
				count(item.linear_operands.len())?,
				count(item.linear_results.len())?,
			)?;
			// A map entry for a live linear value owns a sparse lane map.
			// Allow one full tree node per value before inserting entries.
			self.admit(values, 1536)?;
			if let K::CheckedTake { checks } = &item.kind {
				self.admit(count(checks.len())?, 0)?;
			}
			let destination = match &item.kind {
				K::Constant(value) => {
					if self.paths.is_some() {
						self.admit(1, 1024)?;
						self.layout
							.constants
							.insert(item.results.first().ok_or(Error::InvalidId)?.id, *value);
					}
					continue;
				}
				K::Call { .. } => return Ok(None),
				K::Gate {
					arguments,
					modifiers,
					..
				} => {
					self.admit(add(count(arguments.len())?, count(modifiers.visits())?)?, 0)?;
					if !modifiers.single() {
						return Ok(None);
					}
					if self.measured
						&& arguments
							.iter()
							.any(|id| !self.layout.constants.contains_key(id))
					{
						self.paths = None;
					}
					None
				}
				K::Measure => {
					self.measured = true;
					if let Some((place, value)) = direct_store(item, items.as_slice()) {
						direct = Some(value);
						Some(place)
					} else {
						self.unassigned = self.unassigned.saturating_add(1);
						None
					}
				}
				K::Reset => None,
				K::Barrier { .. } | K::Payload { .. } => {
					counts.operations = add(counts.operations, 1)?;
					if let Some(paths) = &mut self.paths {
						paths.joint(item)?;
					}
					continue;
				}
				K::Store { value, .. } => {
					if direct.take() != Some(*value)
						&& self.measured
						&& !self.layout.constants.contains_key(value)
					{
						self.paths = None;
					}
					continue;
				}
				_ => {
					if let Some(paths) = &mut self.paths
						&& !paths.transport(item, &self.layout)?
					{
						self.paths = None;
					}
					continue;
				}
			};
			counts = self.apply(item, counts, destination)?;
		}
		Ok(Some(counts))
	}

	fn apply<M>(
		&mut self,
		item: &Instruction<R, M>,
		mut counts: Counts,
		destination: Option<&Place>,
	) -> Result<Counts> {
		let is_t = matches!(
			item.kind,
			K::Gate {
				gate: GateKind::T | GateKind::Tdg,
				..
			}
		);
		let lanes = item
			.linear_results
			.iter()
			.map(|result| match result.ty {
				LinearType::Register { width, .. } => width,
				_ => 1,
			})
			.max()
			.unwrap_or(1);
		let n = count(lanes)?;
		counts.operations = add(counts.operations, n)?;
		if is_t {
			counts.t = add(counts.t, n)?;
		}
		if item.linear_operands.len() > 1 {
			counts.multi = add(counts.multi, n)?;
		}
		if self.paths.is_none() {
			return Ok(counts);
		}
		let bit = if let Some(place) = destination {
			let Some(location) = self.layout.location(place, 0) else {
				self.paths = None;
				return Ok(counts);
			};
			Some(location)
		} else {
			None
		};
		let width = add(
			count(item.linear_operands.len().max(1))?,
			u64::from(bit.is_some()),
		)?;
		let visits = n.checked_mul(width).ok_or(Error::WorkLimit)?;
		// Admit a full tree node for every lane or bit before expansion.
		self.admit(visits, 640)?;
		if let Some(paths) = &mut self.paths {
			paths.broadcast(item, lanes, is_t, bit)?;
		}
		Ok(counts)
	}
}

// A direct measurement store shares the layer of its measurement. The
// linear form can restore a register before storing the classical result.
fn direct_store<'a, R, M>(
	measurement: &Instruction<R, M>,
	tail: &'a [Instruction<R, M>],
) -> Option<(&'a Place, ValueId)> {
	let next = tail.iter().find(|item| {
		!matches!(
			item.kind,
			K::Allocate { .. } | K::Take { .. } | K::Put | K::CheckedTake { .. } | K::PutHeld
		)
	})?;
	let K::Store { place, value, .. } = &next.kind else {
		return None;
	};
	(measurement.results.first()?.id == *value).then_some((place, *value))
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

/// A trial keeps its lease only after a provable strict reduction. A
/// tie, unknown comparison or scoring failure drops its storage here.
pub(super) fn improvement(
	incumbent: PortableScore,
	lease: BudgetLease,
	score: impl FnOnce() -> Result<PortableScore>,
) -> Result<Option<(PortableScore, BudgetLease)>> {
	let score = score()?;
	Ok((score.compare(incumbent)? == Some(std::cmp::Ordering::Less)).then_some((score, lease)))
}
