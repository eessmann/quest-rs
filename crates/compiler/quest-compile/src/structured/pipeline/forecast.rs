//! Compare static blocks independently so loops and branches need no guessed frequencies.
use super::super::{
	exact::{self, Context, Wire},
	terminal::append_local_gate,
};
use super::{Result, amount};
use crate::{
	BudgetCategory, BudgetLedger, CostComparison, CostProfile, Program, QuantumRegionBuilder,
	TargetOptions, Verified,
};
use quest_language::{
	classical::ScalarValue,
	ssa::{self, InstructionKind as K},
};
use std::collections::BTreeMap;

fn constants(program: &Program<Verified>) -> BTreeMap<ssa::ValueId, ScalarValue> {
	program
		.ssa()
		.blocks()
		.iter()
		.flat_map(|block| &block.instructions)
		.filter_map(|item| match (&item.kind, item.results.as_slice()) {
			(K::Constant(value), [result]) => Some((result.id, *value)),
			(K::Capture { index, .. }, [result]) => program
				.captures()
				.get(*index)
				.map(|value| (result.id, *value)),
			_ => None,
		})
		.collect()
}

enum Item {
	Gate(exact::ResolvedGate),
	Oracle(crate::OracleFragment, Vec<Wire>),
	Barrier(Vec<Wire>),
}

fn resolve<'a>(
	places: impl Iterator<Item = Option<&'a ssa::Place>>,
	context: &Context<'_>,
	wires: &mut Vec<(Wire, ssa::Place)>,
) -> Option<Vec<Wire>> {
	places
		.map(|place| {
			let place = place?;
			let wire = exact::wire(place, context)?;
			if !wires.iter().any(|(known, _)| *known == wire) {
				wires.push((wire, place.clone()));
			}
			Some(wire)
		})
		.collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum BlockCompare {
	Cost(CostComparison),
	EffectSequenceChanged,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TerminatorKind {
	Jump,
	Branch,
	Return,
	End,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum EffectEvent {
	Measure(ssa::Place),
	Reset(ssa::Place),
	Payload(usize),
	Barrier(Vec<ssa::Place>),
	NonOracleCall(usize),
	DynamicGate,
	NonPure,
	Terminator(Option<TerminatorKind>),
}

/// Extract ordered effect/control skeleton for invariance checking under Native V2.
/// Any difference in sequence rejects comparison as `EffectSequenceChanged` / `Unscorable`.
fn effect_skeleton(program: &Program<Verified>, block: usize) -> Result<Vec<EffectEvent>> {
	let block = program
		.ssa()
		.blocks()
		.get(block)
		.ok_or(crate::Error::InvalidId)?;
	let constants = constants(program);
	let context = Context {
		slots: program.ssa().slots(),
		constants: &constants,
	};
	let mut skeleton = Vec::new();
	for instruction in &block.instructions {
		let event = match &instruction.kind {
			K::Measure { place, .. } => Some(EffectEvent::Measure(place.clone())),
			K::Reset { place, .. } => Some(EffectEvent::Reset(place.clone())),
			K::Payload { capture, .. } => Some(EffectEvent::Payload(*capture)),
			K::Barrier { places, .. } => Some(EffectEvent::Barrier(places.clone())),
			K::Call { region, .. } => {
				let is_oracle = program
					.ssa()
					.program()
					.regions
					.get(region.index())
					.is_some_and(|r| r.oracle.is_some());
				if is_oracle {
					None
				} else {
					Some(EffectEvent::NonOracleCall(region.index()))
				}
			}
			K::Gate { .. } => {
				if exact::gate(instruction, &context).is_none() {
					Some(EffectEvent::DynamicGate)
				} else {
					None
				}
			}
			K::Constant(_) | K::Capture { .. } | K::Input { .. } => None,
			_ => Some(EffectEvent::NonPure),
		};
		if let Some(event) = event {
			skeleton.push(event);
		}
	}
	let term = block.terminator.as_ref().map(|t| match t {
		ssa::Terminator::Jump(_) => TerminatorKind::Jump,
		ssa::Terminator::Branch { .. } => TerminatorKind::Branch,
		ssa::Terminator::Return { .. } => TerminatorKind::Return,
		ssa::Terminator::End { .. } => TerminatorKind::End,
	});
	skeleton.push(EffectEvent::Terminator(term));
	Ok(skeleton)
}

// A block executes its instructions equally often. Comparing every original
// block independently avoids assigning guessed frequencies to branches/loops.
fn block_cost(
	program: &Program<Verified>,
	block: usize,
	options: &TargetOptions,
	ledger: &BudgetLedger,
) -> Result<Option<crate::TargetForecast>> {
	let constants = constants(program);
	let context = Context {
		slots: program.ssa().slots(),
		constants: &constants,
	};
	let structural = options.target().profile() == CostProfile::CliffordTV2;
	let mut wires = Vec::new();
	let mut items = Vec::new();
	for instruction in &program
		.ssa()
		.blocks()
		.get(block)
		.ok_or(crate::Error::InvalidId)?
		.instructions
	{
		let item = match &instruction.kind {
			K::Gate { .. } => {
				let Some(gate) = exact::gate(instruction, &context) else {
					return Ok(None);
				};
				for (wire, place) in gate.wires.iter().zip(&gate.places) {
					if !wires.iter().any(|(known, _)| known == wire) {
						wires.push((*wire, place.clone()));
					}
				}
				Item::Gate(gate)
			}
			K::Barrier { places, .. } if structural => {
				let Some(targets) = resolve(places.iter().map(Some), &context, &mut wires) else {
					return Ok(None);
				};
				Item::Barrier(targets)
			}
			// Dropping effects can shorten a dependency path. Keep the original
			// block when a faithful structural comparison is unavailable.
			K::Measure { .. } | K::Reset { .. } | K::Payload { .. } if structural => {
				return Ok(None);
			}
			K::Call {
				region,
				arguments,
				controls,
				modifiers,
				..
			} => {
				let Some(capture) = program
					.ssa()
					.program()
					.regions
					.get(region.index())
					.and_then(|region| region.oracle.as_ref())
				else {
					return Ok(None);
				};
				if !controls.is_empty() || !modifiers.is_empty() || structural {
					return Ok(None);
				}
				let fragment = program
					.oracle_bank()
					.get(&capture.index())
					.ok_or(crate::Error::InvalidId)?
					.clone();
				let places = arguments.iter().map(|argument| match argument {
					ssa::CallArgument::Reference { place, .. } => Some(place),
					ssa::CallArgument::Value(_) => None,
				});
				let Some(targets) = resolve(places, &context, &mut wires) else {
					return Ok(None);
				};
				Item::Oracle(fragment, targets)
			}
			_ => continue,
		};
		items.push(item);
	}
	if wires.len() > options.target().deployment().width() {
		return Ok(None);
	}
	let bound = local_region(items, &wires)?;
	Ok(Some(options.target().forecast_bound(&bound, ledger)?))
}

fn local_region(
	items: Vec<Item>,
	wires: &[(Wire, ssa::Place)],
) -> crate::Result<crate::BoundRegion> {
	let mut builder = QuantumRegionBuilder::new(wires.len().max(1), 0)?;
	let local = |targets: &[Wire], builder: &QuantumRegionBuilder| {
		targets
			.iter()
			.map(|wire| {
				builder.qubit(
					wires
						.iter()
						.position(|(known, _)| known == wire)
						.ok_or(crate::Error::InvalidId)?,
				)
			})
			.collect::<crate::Result<Vec<_>>>()
	};
	for item in items {
		match item {
			Item::Gate(gate) => {
				append_local_gate(&mut builder, &gate, wires)?;
			}
			Item::Oracle(fragment, targets) => {
				builder.oracle(&fragment, &local(&targets, &builder)?, &[])?;
			}
			Item::Barrier(targets) => {
				builder.barrier(&local(&targets, &builder)?)?;
			}
		}
	}
	builder.finish()?.bind(&[])
}

pub(super) fn compare(
	candidate: &crate::StructuredTerminalOutcome,
	baseline: &crate::StructuredTerminalOutcome,
	blocks: usize,
	options: &TargetOptions,
	ledger: &BudgetLedger,
) -> Result<BlockCompare> {
	// Both selected programs keep their matrix leases throughout scoring.
	// Only the block adapters and their metadata need scratch.
	let bytes = candidate
		.metadata()
		.saturating_add(baseline.metadata())
		.saturating_mul(8);
	let bytes = usize::try_from(bytes).map_err(|_| crate::Error::StorageLimit)?;
	let candidate = candidate.program();
	let baseline = baseline.program();
	let nodes = candidate
		.ssa()
		.blocks()
		.iter()
		.chain(baseline.ssa().blocks())
		.try_fold(0usize, |sum, block| {
			block.instructions.iter().try_fold(sum, |sum, item| {
				let operands = match &item.kind {
					K::Gate {
						arguments,
						operands,
						modifiers,
						..
					} => arguments
						.len()
						.checked_add(operands.len())
						.and_then(|n| n.checked_add(modifiers.len())),
					K::Barrier { places, .. } => Some(places.len()),
					K::Call {
						arguments,
						controls,
						modifiers,
						..
					} => arguments
						.len()
						.checked_add(controls.len())
						.and_then(|n| n.checked_add(modifiers.len())),
					_ => Some(0),
				}
				.ok_or(crate::Error::WorkLimit)?;
				sum.checked_add(operands)
					.and_then(|sum| sum.checked_add(1))
					.ok_or(crate::Error::WorkLimit)
			})
		})?;
	let work = nodes
		.checked_mul(nodes)
		.and_then(|value| value.checked_mul(64))
		.and_then(|value| value.checked_add(bytes))
		.ok_or(crate::Error::WorkLimit)?;
	let _scratch = ledger.reserve(BudgetCategory::Verification, amount(work)?, amount(bytes)?)?;
	let mut better = false;
	for block in 0..blocks {
		if candidate.ssa().blocks().get(block) == baseline.ssa().blocks().get(block) {
			continue;
		}
		if matches!(options.target().profile(), CostProfile::NativeV2(_))
			&& effect_skeleton(candidate, block)? != effect_skeleton(baseline, block)?
		{
			return Ok(BlockCompare::EffectSequenceChanged);
		}
		let Some(candidate) = block_cost(candidate, block, options, ledger)? else {
			return Ok(BlockCompare::Cost(CostComparison::Unscorable));
		};
		let Some(baseline) = block_cost(baseline, block, options, ledger)? else {
			return Ok(BlockCompare::Cost(CostComparison::Unscorable));
		};
		match options
			.target()
			.compare_in_search(&candidate, &baseline, ledger)?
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

#[cfg(test)]
mod tests {
	use super::{block_cost, effect_skeleton};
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
			let forecast = block_cost(&program, block, &options, &ledger)?;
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
