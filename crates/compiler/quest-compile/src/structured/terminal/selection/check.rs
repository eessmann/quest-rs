//! Independent replay from the current verified CFG to the finite input.
//! `Products::verify` and `VerifiedFusionOrder` already checked the other side
//! of that boundary when the embedded search published its winner.
use super::{
	BudgetCategory, BudgetLease, BudgetLedger, Error, FusedRegion, Operation, Owner, Result,
	StructuredOccurrence, Window, count, ssa,
};
use crate::{
	BoundGate, BoundRegion, ControlState, GateAction, MatrixPolicy, structured::exact::Wire,
};
use quest_language::{
	GateKind,
	ssa::{InstructionKind as K, LinearId, RoutineId, SlotId, ValueId},
};
use std::collections::BTreeMap;

type Modifiers = ssa::CallModifiers<ssa::Repetition>;
type Instruction = ssa::Instruction<RoutineId, Modifiers>;
type Block = ssa::Block<RoutineId, Modifiers>;
type Position = (SlotId, usize);

pub(super) struct Constants(BTreeMap<ValueId, f64>);

impl Constants {
	pub fn read(owner: &Owner) -> Self {
		let mut values = BTreeMap::new();
		for op in owner.program().blocks.iter().flat_map(|b| &b.instructions) {
			let [value] = op.results.as_slice() else {
				continue;
			};
			let radians = match op.kind {
				K::Constant(scalar) => scalar.to_f64().ok(),
				K::Capture { index, .. } => owner
					.captures()
					.scalars
					.get(index)
					.and_then(|v| v.to_f64().ok()),
				K::GateParameter { value } => values.get(&value).copied(),
				_ => None,
			};
			if let Some(angle) = radians {
				values.insert(value.id, angle);
			}
		}
		Self(values)
	}
}

pub(super) struct BlockCheck<'a> {
	block: &'a Block,
	values: &'a Constants,
	wires: BTreeMap<LinearId, Position>,
	held: usize,
	next: usize,
}

impl<'a> BlockCheck<'a> {
	pub fn new(owner: &'a Owner, handle: ssa::BlockHandle, values: &'a Constants) -> Result<Self> {
		let block = owner.block(handle).ok_or(Error::InvalidId)?;
		let table = owner.program();
		let row = table.routine(block.region).ok_or(Error::InvalidId)?;
		if !matches!(row.body, ssa::RoutineBody::ControlFlow { .. }) {
			return Err(Error::InvalidId.into());
		}
		// Only single-qubit mutable formals are eligible inside a procedure.
		// An entry register must first be taken at a known index.
		let slots = table
			.slots
			.iter()
			.filter(|slot| slot.region == row.id && matches!(slot.ty, ssa::Type::Qubit(_)));
		let mut wires = BTreeMap::new();
		if row.id == table.entry {
			for (slot, arg) in slots.zip(&block.linear_arguments) {
				wires.insert(arg.id, (slot.id, 0));
			}
		} else {
			let params = row
				.parameters
				.iter()
				.filter_map(|slot| table.slots.get(slot.index()))
				.filter(|slot| matches!(slot.ty, ssa::Type::Qubit(_)));
			for (slot, arg) in params.zip(&block.linear_arguments) {
				if slot.ty == ssa::Type::Qubit(1) && slot.mutable {
					wires.insert(arg.id, (slot.id, 0));
				}
			}
		}
		Ok(Self {
			block,
			values,
			wires,
			held: 0,
			next: 0,
		})
	}

	fn advance(&mut self, position: usize, inside: bool) -> Result<&'a Instruction> {
		let before = self
			.block
			.instructions
			.get(self.next..position)
			.ok_or(Error::InvalidId)?;
		for op in before {
			match &op.kind {
				K::Take { indices } => {
					let Some(&base) = self
						.wires
						.get(op.linear_operands.first().ok_or(Error::InvalidId)?)
					else {
						continue;
					};
					let mut defs = op.linear_results.iter();
					self.wires
						.insert(defs.next().ok_or(Error::InvalidId)?.id, base);
					for (output, &index) in defs.zip(indices) {
						self.wires.insert(output.id, (base.0, index));
					}
					continue;
				}
				K::Constant(_) | K::Put => (),
				_ if inside => return Err(Error::InvalidId.into()),
				K::Allocate { slot } => {
					self.wires.insert(
						op.linear_results.first().ok_or(Error::InvalidId)?.id,
						(*slot, 0),
					);
				}
				K::CheckedTake { .. } => {
					self.held = self.held.checked_add(1).ok_or(Error::InvalidId)?;
				}
				K::PutHeld => self.held = self.held.checked_sub(1).ok_or(Error::InvalidId)?,
				_ => (),
			}
			for (value, def) in op.linear_operands.iter().zip(&op.linear_results) {
				if let Some(&wire) = self.wires.get(value) {
					self.wires.insert(def.id, wire);
				}
			}
		}
		if self.held != 0 {
			return Err(Error::InvalidId.into());
		}
		self.next = position.checked_add(1).ok_or(Error::InvalidId)?;
		Ok(self
			.block
			.instructions
			.get(position)
			.ok_or(Error::InvalidId)?)
	}

	pub fn admit(
		&mut self,
		inputs: Vec<StructuredOccurrence>,
		wires: &[Wire],
		bound: &BoundRegion,
		fused: FusedRegion,
		lease: BudgetLease,
		ledger: &BudgetLedger,
	) -> Result<Window> {
		if fused.source_bound_snapshot_id() != bound.snapshot_id()
			|| bound.instructions().len() != inputs.len()
			|| !(2..=64).contains(&inputs.len())
			|| bound.num_qubits() != wires.len()
		{
			return Err(Error::InvalidId.into());
		}

		let mut interface = Vec::with_capacity(wires.len());
		let mut outputs = Vec::with_capacity(wires.len());
		let mut bindings = Vec::with_capacity(inputs.len());
		for (factor, gate) in bound.instructions().iter().zip(&inputs) {
			let op = self.advance(gate.instruction, !bindings.is_empty())?;
			if self.block.id != gate.block
				|| op.span != gate.span
				|| op.linear_operands.len() != op.linear_results.len()
				|| op.linear_results.iter().any(|v| {
					!matches!(
						v.ty,
						ssa::LinearType::Qubit | ssa::LinearType::Register { width: 1, .. }
					)
				}) {
				return Err(Error::InvalidId.into());
			}
			let mut local = Vec::with_capacity(op.linear_operands.len());
			for (id, result) in op.linear_operands.iter().zip(&op.linear_results) {
				let wire = *self.wires.get(id).ok_or(Error::InvalidId)?;
				self.wires.insert(result.id, wire);
				let index = interface
					.iter()
					.position(|w| *w == wire)
					.unwrap_or_else(|| {
						interface.push(wire);
						outputs.push(result.id);
						outputs.len().saturating_sub(1)
					});
				*outputs.get_mut(index).ok_or(Error::InvalidId)? = result.id;
				local.push(index);
			}
			verify_gate(op, factor.operation(), &local, self.values)?;
			bindings.push(local);
		}
		if interface
			.iter()
			.copied()
			.ne(wires.iter().map(|w| (w.slot, w.index)))
		{
			return Err(Error::InvalidId.into());
		}
		check_products(&fused, ledger)?;
		Ok(Window {
			inputs,
			interface,
			outputs,
			bindings,
			fused,
			_lease: lease,
		})
	}
}

fn verify_gate(
	source: &Instruction,
	factor: &Operation,
	local: &[usize],
	values: &Constants,
) -> Result<()> {
	let K::Gate {
		gate,
		arguments,
		modifiers,
	} = &source.kind
	else {
		return Err(Error::InvalidId.into());
	};
	if modifiers.repeat != ssa::Repetition::Fixed(ssa::RepeatCount::ONE) {
		return Err(Error::InvalidId.into());
	}
	let operands = factor.operands();
	let controls = modifiers
		.controls
		.iter()
		.copied()
		.chain(std::iter::repeat_n(
			ControlState::One,
			gate.definition().intrinsic_controls,
		))
		.collect::<Vec<_>>();
	let targets = local.get(controls.len()..).ok_or(Error::InvalidId)?;
	let mut signs = local.iter().copied().zip(controls).collect::<Vec<_>>();
	signs.sort_unstable();
	if signs.into_iter().ne(operands
		.controls()
		.iter()
		.map(|c| (c.qubit().index(), c.state())))
		|| targets
			.iter()
			.copied()
			.ne(operands.targets().iter().map(|q| q.index()))
	{
		return Err(Error::InvalidId.into());
	}
	let args = arguments
		.iter()
		.map(|id| values.0.get(id).copied().ok_or(Error::InvalidId))
		.collect::<crate::Result<Vec<_>>>()?;
	let action = if *gate == GateKind::GlobalPhase {
		GateAction::GlobalPhase(*args.first().ok_or(Error::InvalidId)?)
	} else {
		GateAction::Gate(BoundGate::from_kind(*gate, &args)?)
	};
	let expected = if modifiers.adjoint {
		action.adjoint()
	} else {
		action
	};
	match (expected, factor) {
		(GateAction::Gate(a), Operation::Gate { gate: b, .. })
			if a.kind() == b.kind()
				&& a.parameters()
					.map(f64::to_bits)
					.eq(b.parameters().map(f64::to_bits)) =>
		{
			Ok(())
		}
		(GateAction::GlobalPhase(a), Operation::GlobalPhase { radians, .. })
			if a.to_bits() == radians.to_bits() =>
		{
			Ok(())
		}
		_ => Err(Error::InvalidId.into()),
	}
}

// Retain the original product without replacing its native evidence.
fn check_products(fused: &FusedRegion, ledger: &BudgetLedger) -> Result<()> {
	for item in fused.instructions() {
		match item.operation() {
			Operation::Numerical { matrix, .. } => {
				let work = matrix.dimension().saturating_pow(3).saturating_mul(16);
				let _gram = ledger.reserve(
					BudgetCategory::Verification,
					count(work)?,
					count(matrix.bytes())?,
				)?;
				matrix
					.check_unitary(1e-10, MatrixPolicy::default())
					.map_err(Error::from)?;
			}
			Operation::Gate { .. } | Operation::GlobalPhase { .. } => (),
			_ => return Err(Error::InvalidId.into()),
		}
	}
	Ok(())
}
