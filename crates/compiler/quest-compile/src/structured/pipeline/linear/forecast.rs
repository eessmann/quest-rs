//! Compare only original blocks. A synthetic oracle is priced at its caller.
use super::{
	super::{Result, amount},
	BlockCompare,
};
use crate::{
	BudgetCategory, BudgetLedger, CostComparison, CostProfile, Error, OracleFragment,
	QuantumRegionBuilder, TargetForecast, TargetOptions,
	structured::{
		edit::{Editor, ResolvedGate, View},
		exact::Wire,
		terminal::linear::{Graph, append_local_gate, scan_items},
	},
};
use quest_language::{
	classical::ScalarValue,
	semantic::CompileLimits,
	ssa::{
		SlotId,
		linear::{Block, CallArgument, InstructionKind as K},
	},
};
use std::collections::BTreeMap;

#[derive(PartialEq, Eq)]
enum Operand {
	Static(SlotId, Option<usize>),
	Checked { group: usize, position: usize },
}

#[derive(PartialEq)]
struct Effect<'a> {
	kind: &'a K,
	operands: Vec<Operand>,
}

// The check itself carries its ordered expressions and register origins.
// Select by the check's ordinal in the effect sequence, even with multiple
// groups open. New take/put and call result IDs never enter the comparison.
fn effects<'a>(graph: &Graph, block: &'a Block, view: &View<'_>) -> Result<Vec<Effect<'a>>> {
	let mut checked = BTreeMap::new();
	let mut events = Vec::new();
	for (index, op) in block.instructions.iter().enumerate() {
		match &op.kind {
			K::Take { .. }
			| K::Put
			| K::PutHeld
			| K::Allocate { .. }
			| K::Constant(_)
			| K::Capture { .. }
			| K::Input { .. } => continue,
			K::Gate { .. } if view.gate(index).is_some() => continue,
			K::Call { region, .. }
				if graph
					.program
					.regions()
					.get(region.index())
					.is_some_and(|r| r.oracle.is_some()) =>
			{
				continue;
			}
			K::CheckedTake { .. } => {
				let group = events.len();
				checked.extend(
					op.linear_results
						.iter()
						.skip(op.linear_operands.len())
						.enumerate()
						.map(|(position, value)| (value.id, Operand::Checked { group, position })),
				);
			}
			_ => (),
		}
		let operands = op
			.linear_operands
			.iter()
			.map(|id| {
				if let Some((slot, index)) = view.origin(*id) {
					Ok(Operand::Static(slot, index))
				} else {
					checked.remove(id).ok_or(Error::InvalidId)
				}
			})
			.collect::<crate::Result<Vec<_>>>()?;
		events.push(Effect {
			kind: &op.kind,
			operands,
		});
	}
	Ok(events)
}

enum Item<'a> {
	Gate(&'a ResolvedGate),
	Oracle(&'a OracleFragment, Vec<Wire>),
	Barrier(Vec<Wire>),
}

fn block_cost(
	graph: &Graph,
	block: &Block,
	view: &View<'_>,
	options: &TargetOptions,
	ledger: &BudgetLedger,
) -> Result<Option<TargetForecast>> {
	let structural = options.target().profile() == CostProfile::CliffordTV2;
	let mut wires = Vec::new();
	let mut items = Vec::new();
	for (index, op) in block.instructions.iter().enumerate() {
		let item = match &op.kind {
			K::Gate { .. } => {
				let Some(gate) = view.gate(index) else {
					return Ok(None);
				};
				Item::Gate(gate)
			}
			K::Barrier { all } if structural => {
				let targets = if *all {
					Vec::new()
				} else {
					let Some(targets) = op
						.linear_operands
						.iter()
						.map(|id| view.wire(*id))
						.collect::<Option<Vec<_>>>()
					else {
						return Ok(None);
					};
					targets
				};
				Item::Barrier(targets)
			}
			K::Measure | K::Reset | K::Payload { .. } | K::Call { .. } if structural => {
				return Ok(None);
			}
			K::Call {
				region,
				arguments,
				modifiers,
				..
			} => {
				let Some(capture) = graph
					.program
					.regions()
					.get(region.index())
					.and_then(|r| r.oracle.as_ref())
				else {
					return Ok(None);
				};
				if !modifiers.is_empty()
					|| arguments.len() != op.linear_operands.len()
					|| arguments
						.iter()
						.any(|arg| !matches!(arg, CallArgument::Quantum))
				{
					return Ok(None);
				}
				let fragment = graph.bank.get(&capture.index()).ok_or(Error::InvalidId)?;
				let Some(targets) = op
					.linear_operands
					.iter()
					.map(|id| view.wire(*id))
					.collect::<Option<Vec<_>>>()
				else {
					return Ok(None);
				};
				Item::Oracle(fragment, targets)
			}
			_ => continue,
		};
		for &wire in match &item {
			Item::Gate(gate) => &gate.wires,
			Item::Oracle(_, targets) | Item::Barrier(targets) => targets,
		} {
			if !wires.contains(&wire) {
				wires.push(wire);
			}
		}
		items.push(item);
	}
	if wires.len() > options.target().deployment().width() {
		return Ok(None);
	}
	let bound = local_region(items, &wires)?;
	Ok(Some(options.target().forecast_bound(&bound, ledger)?))
}

fn local_region(items: Vec<Item<'_>>, wires: &[Wire]) -> crate::Result<crate::BoundRegion> {
	let mut builder = QuantumRegionBuilder::new(wires.len().max(1), 0)?;
	for item in items {
		let local = |targets: &[Wire], builder: &QuantumRegionBuilder| {
			targets
				.iter()
				.map(|wire| {
					builder.qubit(
						wires
							.iter()
							.position(|w| w == wire)
							.ok_or(Error::InvalidId)?,
					)
				})
				.collect::<crate::Result<Vec<_>>>()
		};
		match item {
			Item::Gate(gate) => append_local_gate(&mut builder, gate, wires)?,
			Item::Oracle(fragment, targets) => {
				builder.oracle(fragment, &local(&targets, &builder)?, &[])?;
			}
			Item::Barrier(targets) => {
				builder.barrier(&local(&targets, &builder)?)?;
			}
		}
	}
	builder.finish()?.bind(&[])
}

pub(super) fn compare(
	candidate: &Graph,
	baseline: &Graph,
	captures: &[ScalarValue],
	blocks: usize,
	options: &TargetOptions,
	ledger: &BudgetLedger,
) -> Result<BlockCompare> {
	let bytes = candidate
		.lease
		.bytes()
		.saturating_add(baseline.lease.bytes())
		.saturating_mul(8);
	let bytes = usize::try_from(bytes).map_err(|_| Error::StorageLimit)?;
	let nodes = scan_items(&candidate.program)?
		.checked_add(scan_items(&baseline.program)?)
		.ok_or(Error::WorkLimit)?;
	let work = nodes
		.checked_mul(nodes)
		.and_then(|n| n.checked_mul(64))
		.and_then(|n| n.checked_add(bytes))
		.ok_or(Error::WorkLimit)?;
	let _scratch = ledger.reserve(BudgetCategory::Verification, amount(work)?, amount(bytes)?)?;
	let limits = |graph: &Graph| -> crate::Result<CompileLimits> {
		Ok(CompileLimits {
			storage_bytes: usize::try_from(graph.lease.bytes().saturating_mul(4))
				.map_err(|_| Error::StorageLimit)?,
			..CompileLimits::default()
		})
	};
	let mut left = Editor::new(&candidate.program, captures, limits(candidate)?, work)?;
	let mut right = Editor::new(&baseline.program, captures, limits(baseline)?, work)?;
	let mut better = false;
	for index in 0..blocks {
		let a = candidate
			.program
			.blocks()
			.get(index)
			.ok_or(Error::InvalidId)?;
		let b = baseline
			.program
			.blocks()
			.get(index)
			.ok_or(Error::InvalidId)?;
		if a == b {
			continue;
		}
		let av = left.block(
			candidate
				.program
				.block_handle(a.id)
				.ok_or(Error::InvalidId)?,
		)?;
		let bv = right.block(
			baseline
				.program
				.block_handle(b.id)
				.ok_or(Error::InvalidId)?,
		)?;
		if matches!(options.target().profile(), CostProfile::NativeV2(_))
			&& (a.terminator.as_ref().map(std::mem::discriminant)
				!= b.terminator.as_ref().map(std::mem::discriminant)
				|| effects(candidate, a, &av)? != effects(baseline, b, &bv)?)
		{
			return Ok(BlockCompare::EffectSequenceChanged);
		}
		let Some(proposal) = block_cost(candidate, a, &av, options, ledger)? else {
			return Ok(BlockCompare::Cost(CostComparison::Unscorable));
		};
		let Some(incumbent) = block_cost(baseline, b, &bv, options, ledger)? else {
			return Ok(BlockCompare::Cost(CostComparison::Unscorable));
		};
		match options
			.target()
			.compare_in_search(&proposal, &incumbent, ledger)?
		{
			CostComparison::Better => better = true,
			CostComparison::Equal => (),
			other => return Ok(BlockCompare::Cost(other)),
		}
	}
	Ok(BlockCompare::Cost(if better {
		CostComparison::Better
	} else {
		CostComparison::Equal
	}))
}
