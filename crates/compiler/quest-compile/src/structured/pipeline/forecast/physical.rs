//! The native forecast consumes the same ordered operations as execution.
mod definitions;
use super::{BlockCompare, Result, amount, ordered_effects};
use crate::{
	BudgetCategory, BudgetLedger, CostComparison, Error, Operation, OptimizationTarget,
	QuantumRegionBuilder, TargetForecast, TargetOptions,
	structured::{
		edit::{Editor, View},
		exact::Wire,
		pipeline::selection::Choice,
		terminal::append_local_gate,
	},
};
use quest_language::{
	semantic::CompileLimits,
	ssa::{self, InstructionKind as K, RoutineId},
};

type Block = ssa::Block<RoutineId, ssa::CallModifiers<ssa::Repetition>>;

fn projected(operation: &Operation, mapping: &[crate::QubitId]) -> crate::Result<Operation> {
	let crate::MappedOperands { targets, controls } =
		crate::remap_operands(operation.operands(), mapping, &[])?;
	Ok(match operation {
		Operation::Numerical { matrix, .. } => Operation::Numerical {
			matrix: matrix.clone(),
			targets,
			controls,
		},
		Operation::Gate { gate, .. } => Operation::Gate {
			gate: gate.clone(),
			targets,
			controls,
		},
		Operation::GlobalPhase { radians, .. } => Operation::GlobalPhase {
			radians: *radians,
			controls,
		},
		_ => return Err(Error::InvalidId),
	})
}

fn captured_matrix(
	matrix: &crate::NumericalOperator,
	control_states: &[bool],
	ids: &[crate::QubitId],
) -> crate::Result<Operation> {
	let (signed, targets) = ids
		.split_at_checked(control_states.len())
		.ok_or(Error::InvalidId)?;
	let controls = signed
		.iter()
		.zip(control_states.iter())
		.map(|(&q, &positive)| {
			crate::Control::new(
				q,
				if positive {
					crate::ControlState::One
				} else {
					crate::ControlState::Zero
				},
			)
		})
		.collect();
	Ok(Operation::Numerical {
		matrix: matrix.clone(),
		targets: targets.into(),
		controls,
	})
}

fn cost(
	plan: &Choice,
	block: &Block,
	view: &View<'_, RoutineId>,
	wires: &[Wire],
	target: &OptimizationTarget,
	ledger: &BudgetLedger,
) -> Result<Option<TargetForecast>> {
	let width = wires.len().max(1);
	let handle = plan
		.owner()
		.block_handle(block.id)
		.ok_or(Error::InvalidId)?;
	let mut builder = QuantumRegionBuilder::new(width, 0)?;
	let mut emissions = Vec::new();
	let structural = target.profile() == crate::CostProfile::CliffordTV2;
	for (index, op) in block.instructions.iter().enumerate() {
		let qubit = |wire: Wire| {
			builder.qubit(
				wires
					.iter()
					.position(|w| *w == wire)
					.ok_or(Error::InvalidId)?,
			)
		};
		match &op.kind {
			K::Gate { .. } => {
				if let Some(site) = plan.windows().site(handle, index) {
					if let Some(window) = site.emission {
						let map = window
							.interface()
							.iter()
							.map(|&(slot, index)| qubit(Wire { slot, index }))
							.collect::<crate::Result<Vec<_>>>()?;
						for operation in window.operations() {
							emissions.push(Some(projected(operation, &map)?));
						}
					}
				} else {
					let Some(gate) = view.gate(index) else {
						return Ok(None);
					};
					append_local_gate(&mut builder, gate, wires)?;
					emissions.push(None);
				}
			}
			K::Barrier { all } if structural => {
				let mut qubits = Vec::new();
				if !all {
					for id in &op.linear_operands {
						let Some(wire) = view.wire(*id) else {
							return Ok(None);
						};
						qubits.push(qubit(wire)?);
					}
				}
				builder.barrier(&qubits)?;
			}
			K::Measure | K::Reset | K::Payload { .. } if structural => return Ok(None),
			K::Payload { capture } => {
				let Some(crate::QuantumPayload::Matrix {
					matrix,
					control_states,
				}) = plan.owner().captures().quantum.get(capture)
				else {
					return Ok(None);
				};
				let mut ids = Vec::with_capacity(op.linear_operands.len());
				for id in &op.linear_operands {
					let Some(wire) = view.wire(*id) else {
						return Ok(None);
					};
					ids.push(qubit(wire)?);
				}
				emissions.push(Some(captured_matrix(matrix, control_states, &ids)?));
			}
			K::Call { .. } => return Ok(None),
			_ => (),
		}
	}
	let singles = builder.finish()?.bind(&[])?;
	if structural {
		return Ok(Some(target.forecast_bound(&singles, ledger)?));
	}
	let mut gates = singles.instructions().iter();
	let operations = emissions
		.iter()
		.map(|op| {
			op.as_ref()
				.or_else(|| gates.next().map(crate::Instruction::operation))
				.ok_or(Error::InvalidId)
		})
		.collect::<crate::Result<Vec<_>>>()?;
	Ok(Some(target.forecast_operations(
		width,
		operations.into_iter(),
		ledger,
	)?))
}

type Owner = ssa::VerifiedRoutineProgram;

fn bytes(owner: &Owner) -> usize {
	owner.retained_bytes().saturating_sub(owner.capture_bytes())
}

fn limits(owner: &Owner) -> CompileLimits {
	CompileLimits {
		storage_bytes: owner
			.retained_bytes()
			.saturating_add(bytes(owner).saturating_mul(8)),
		..Default::default()
	}
}

// The two costs share wire identities, including a wire that occurs on only one side.
fn layout<'a>(
	blocks: impl IntoIterator<Item = (&'a Block, &'a View<'a, RoutineId>)>,
	ledger: &BudgetLedger,
) -> Result<Vec<Wire>> {
	let mut wires = Vec::new();
	for (block, view) in blocks {
		let count = block
			.instructions
			.iter()
			.fold(0usize, |n, op| n.saturating_add(op.linear_operands.len()));
		// Includes the local projection of ordinary gates and terminal products.
		ledger.charge_work(amount(
			count
				.saturating_add(wires.len())
				.saturating_pow(2)
				.saturating_mul(4),
		)?)?;
		for wire in block
			.instructions
			.iter()
			.flat_map(|op| &op.linear_operands)
			.filter_map(|id| view.wire(*id))
		{
			if !wires.contains(&wire) {
				wires.push(wire);
			}
		}
	}
	Ok(wires)
}

pub(in crate::structured::pipeline) fn forecast_selected(
	plan: &Choice,
	handle: ssa::BlockHandle,
	target: &OptimizationTarget,
	ledger: &BudgetLedger,
) -> Result<Option<TargetForecast>> {
	let owner = plan.owner();
	let block = owner.block(handle).ok_or(Error::InvalidId)?;
	if !matches!(
		owner
			.program()
			.routine(block.region)
			.ok_or(Error::InvalidId)?
			.body,
		ssa::RoutineBody::ControlFlow { .. }
	) {
		return Ok(None);
	}
	let work = bytes(owner).saturating_mul(16);
	let _hold = ledger.reserve(BudgetCategory::Verification, amount(work)?, amount(work)?)?;
	let mut editor = Editor::bound(owner, limits(owner), work)?;
	let view = editor.block(handle)?;
	let wires = layout([(block, &view)], ledger)?;
	if wires.len() > target.deployment().width() {
		return Ok(None);
	}
	cost(plan, block, &view, &wires, target, ledger)
}

pub(in crate::structured::pipeline) fn compare_selected(
	proposal: &Choice,
	baseline: &Choice,
	options: &TargetOptions,
	ledger: &BudgetLedger,
) -> Result<BlockCompare> {
	let a = proposal.owner();
	let b = baseline.owner();

	let scratch = bytes(a).saturating_add(bytes(b)).saturating_mul(16);
	let work = scratch;
	let _hold = ledger.reserve(
		BudgetCategory::Verification,
		amount(work)?,
		amount(scratch)?,
	)?;

	if !definitions::compatible(a, b) {
		return Ok(BlockCompare::Cost(CostComparison::Unscorable));
	}
	let mut left = Editor::bound(a, limits(a), work)?;
	let mut right = Editor::bound(b, limits(b), work)?;
	let target = options.target();
	let mut better = false;
	for (x, y) in a.program().blocks.iter().zip(&b.program().blocks) {
		if x == y && !proposal.windows().affects(x.id) && !baseline.windows().affects(y.id) {
			continue;
		}
		if !matches!(
			a.program().routine(x.region).ok_or(Error::InvalidId)?.body,
			ssa::RoutineBody::ControlFlow { .. }
		) {
			continue;
		}
		let av = left.block(a.block_handle(x.id).ok_or(Error::InvalidId)?)?;
		let bv = right.block(b.block_handle(y.id).ok_or(Error::InvalidId)?)?;
		if x.terminator != y.terminator
			|| ordered_effects(x, &av, |_| false)? != ordered_effects(y, &bv, |_| false)?
		{
			return Ok(BlockCompare::EffectSequenceChanged);
		}
		let wires = layout([(x, &av), (y, &bv)], ledger)?;
		if wires.len() > target.deployment().width() {
			return Ok(BlockCompare::Cost(CostComparison::Unscorable));
		}
		let Some(new) = cost(proposal, x, &av, &wires, target, ledger)? else {
			return Ok(BlockCompare::Cost(CostComparison::Unscorable));
		};
		let Some(old) = cost(baseline, y, &bv, &wires, target, ledger)? else {
			return Ok(BlockCompare::Cost(CostComparison::Unscorable));
		};
		match target.compare_in_search(&new, &old, ledger)? {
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
