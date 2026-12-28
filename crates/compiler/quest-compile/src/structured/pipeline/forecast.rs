//! Compare only original blocks. A synthetic oracle is priced at its caller.
use super::{Result, amount};
use crate::{
	BudgetCategory, BudgetLedger, CostComparison, CostProfile, Error, OracleFragment, Program,
	QuantumRegionBuilder, StructuredTerminalOutcome, TargetForecast, TargetOptions, Verified,
	structured::{
		edit::{Editor, ResolvedGate, View},
		exact::Wire,
		terminal::{append_local_gate, scan_items},
	},
};
use quest_language::{
	semantic::CompileLimits,
	ssa::{Block, CallArgument, InstructionKind as K, SlotId},
};
use std::collections::BTreeMap;

#[derive(Debug, PartialEq, Eq)]
enum Operand {
	Static(SlotId, Option<usize>),
	Checked { group: usize, position: usize },
}

#[derive(Debug, PartialEq)]
struct Effect<'a, R = quest_language::ssa::RegionId, M = Vec<quest_language::ssa::GateModifier>> {
	kind: &'a K<R, M>,
	results: &'a [quest_language::ssa::Value],
	scalar_bits: Option<u64>,
	operands: Vec<Operand>,
}

// The check itself carries its ordered expressions and register origins.
// Select by the check's ordinal in the effect sequence, even with multiple
// groups open. New take/put and call result IDs never enter the comparison.
fn effects<'a>(
	graph: &Program<Verified>,
	block: &'a Block,
	view: &View<'_>,
) -> Result<Vec<Effect<'a>>> {
	ordered_effects(block, view, |kind| match kind {
		K::Allocate { .. } | K::Constant(_) | K::Capture { .. } | K::Input { .. } => true,
		K::Call { region, .. } => graph
			.ssa()
			.regions()
			.get(region.index())
			.is_some_and(|r| r.oracle.is_some()),
		_ => false,
	})
}

fn ordered_effects<'a, R, M>(
	block: &'a Block<R, M>,
	view: &View<'_, R>,
	ignore: impl Fn(&K<R, M>) -> bool,
) -> Result<Vec<Effect<'a, R, M>>> {
	let mut checked = BTreeMap::new();
	let mut events = Vec::new();
	for (index, op) in block.instructions.iter().enumerate() {
		match &op.kind {
			K::Take { .. } | K::Put | K::PutHeld => continue,
			K::Gate { .. } if view.gate(index).is_some() => continue,
			kind if ignore(kind) => continue,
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
			results: &op.results,
			scalar_bits: match &op.kind {
				K::Constant(v) => v.to_f64().ok().map(f64::to_bits),
				_ => None,
			},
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
	graph: &Program<Verified>,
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
					.ssa()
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
				let fragment = graph
					.oracle_bank()
					.get(&capture.index())
					.ok_or(Error::InvalidId)?;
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
	candidate: &StructuredTerminalOutcome,
	baseline: &StructuredTerminalOutcome,
	blocks: usize,
	options: &TargetOptions,
	ledger: &BudgetLedger,
) -> Result<BlockCompare> {
	let bytes = candidate
		.metadata()
		.saturating_add(baseline.metadata())
		.saturating_mul(8);
	let bytes = usize::try_from(bytes).map_err(|_| Error::StorageLimit)?;
	let nodes = scan_items(candidate.program().ssa())?
		.checked_add(scan_items(baseline.program().ssa())?)
		.ok_or(Error::WorkLimit)?;
	let work = nodes
		.checked_mul(nodes)
		.and_then(|n| n.checked_mul(64))
		.and_then(|n| n.checked_add(bytes))
		.ok_or(Error::WorkLimit)?;
	let _scratch = ledger.reserve(BudgetCategory::Verification, amount(work)?, amount(bytes)?)?;
	let limits = |graph: &StructuredTerminalOutcome| -> crate::Result<CompileLimits> {
		Ok(CompileLimits {
			storage_bytes: usize::try_from(graph.metadata().saturating_mul(4))
				.map_err(|_| Error::StorageLimit)?,
			..CompileLimits::default()
		})
	};
	let mut left = Editor::new(
		candidate.program().ssa(),
		candidate.program().captures(),
		limits(candidate)?,
		work,
	)?;
	let mut right = Editor::new(
		baseline.program().ssa(),
		baseline.program().captures(),
		limits(baseline)?,
		work,
	)?;
	let candidate = candidate.program();
	let baseline = baseline.program();
	let mut better = false;
	for index in 0..blocks {
		let a = candidate
			.ssa()
			.blocks()
			.get(index)
			.ok_or(Error::InvalidId)?;
		let b = baseline.ssa().blocks().get(index).ok_or(Error::InvalidId)?;
		if a == b {
			continue;
		}
		let av = left.block(candidate.ssa().block_handle(a.id).ok_or(Error::InvalidId)?)?;
		let bv = right.block(baseline.ssa().block_handle(b.id).ok_or(Error::InvalidId)?)?;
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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum BlockCompare {
	Cost(CostComparison),
	EffectSequenceChanged,
}

#[cfg_attr(
	not(test),
	expect(dead_code, reason = "checked selections await target dispatch")
)]
mod physical;
pub(super) use physical::{compare_selected, forecast_selected};

#[cfg(test)]
mod tests {
	use super::{CompileLimits, Editor, Effect, block_cost, effects};
	fn effect_skeleton(
		program: &Program<crate::Verified>,
		index: usize,
	) -> super::Result<Vec<Effect<'_>>> {
		let graph = program.ssa();
		let block = graph.blocks().get(index).ok_or(Error::InvalidId)?;
		let mut editor = Editor::new(graph, program.captures(), CompileLimits::default(), 100_000)?;
		let view = editor.block(graph.block_handle(block.id).ok_or(Error::InvalidId)?)?;
		effects(program, block, &view)
	}
	use crate::{
		BudgetLedger, Constructed, CostProfile, DeploymentKind, DeploymentSnapshot, Error,
		OptimizationTarget, Program, TargetOptions,
	};
	use googletest::{Result, prelude::*};

	#[gtest]
	fn t_depth_crosses_barriers_and_unmodeled_effects_decline_a_comparison() -> Result<()> {
		let deployment =
			DeploymentSnapshot::new(DeploymentKind::StateVector, 2, false, false, false, 0, 1, 4)?;
		let options = TargetOptions::default_for(OptimizationTarget::once(
			deployment,
			CostProfile::CliffordTV2,
		)?);
		let ledger = BudgetLedger::new(options.limits());
		for (between, expected) in [("", Some(1)), ("barrier a,b;", Some(2)), ("reset a;", None)] {
			let source = format!("qubit a; qubit b; t a; {between} t b;");
			let program = Program::<Constructed>::parse(&source, "depth.qasm")?.verify()?;
			let block = program
				.ssa()
				.blocks()
				.iter()
				.position(|b| {
					b.instructions.iter().any(|i| {
						matches!(i.kind, quest_language::ssa::InstructionKind::Gate { .. })
					})
				})
				.ok_or(Error::InvalidId)?;
			let graph = program.ssa();
			let block = graph.blocks().get(block).ok_or(Error::InvalidId)?;
			let mut editor =
				Editor::new(graph, program.captures(), CompileLimits::default(), 100_000)?;
			let view = editor.block(graph.block_handle(block.id).ok_or(Error::InvalidId)?)?;
			let forecast = block_cost(&program, block, &view, &options, &ledger)?;
			expect_eq!(
				forecast
					.and_then(|f| f.clifford())
					.map(crate::CliffordCost::t_depth),
				expected
			);
		}
		Ok(())
	}

	#[gtest]
	fn native_v2_effect_skeleton_detects_reordered_or_dropped_effects() -> Result<()> {
		let a =
			Program::<Constructed>::parse("qubit q; bit b = measure q; reset q;", "eff_a.qasm")?
				.verify()?;
		let b =
			Program::<Constructed>::parse("qubit q; reset q; bit b = measure q;", "eff_b.qasm")?
				.verify()?;
		let sa = effect_skeleton(&a, 0).map_err(|_| Error::InvalidId)?;
		let sb = effect_skeleton(&b, 0).map_err(|_| Error::InvalidId)?;
		expect_ne!(sa, sb);

		let m1 = Program::<Constructed>::parse(
			"qubit a; qubit b; bit c0 = measure a; bit c1 = measure b;",
			"meas_ab.qasm",
		)?
		.verify()?;
		let m2 = Program::<Constructed>::parse(
			"qubit a; qubit b; bit c0 = measure b; bit c1 = measure a;",
			"meas_ba.qasm",
		)?
		.verify()?;
		expect_ne!(
			effect_skeleton(&m1, 0).map_err(|_| Error::InvalidId)?,
			effect_skeleton(&m2, 0).map_err(|_| Error::InvalidId)?
		);
		Ok(())
	}
}
