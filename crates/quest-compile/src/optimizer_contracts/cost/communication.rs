//! Ordered traces for communication whose cost cannot be predicted.
use crate::{
	BoundGate, BudgetCategory, BudgetLease, BudgetLedger, Control, ControlState, Error,
	NumericalOperator, Operation, QubitId, RegionPlan, Result, dispatch_recipe::MatrixRecipe,
};
use std::sync::Arc;

/// Owned ordered operation-content trace. Its allowance follows all shared clones.
#[derive(Debug)]
pub struct OpaqueTrace {
	tokens: Vec<u64>,
	_allowance: BudgetLease,
}
impl OpaqueTrace {
	pub(super) fn tokens(&self) -> &[u64] {
		&self.tokens
	}
}
impl PartialEq for OpaqueTrace {
	fn eq(&self, other: &Self) -> bool {
		self.tokens == other.tokens
	}
}
impl Eq for OpaqueTrace {}

/// Communication is either counted or an ordered opaque operation signature.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommunicationCost {
	Known(u64),
	Opaque(Arc<OpaqueTrace>),
}
impl CommunicationCost {
	#[must_use]
	pub const fn known(count: u64) -> Self {
		Self::Known(count)
	}
	/// Record ordered operations and their matrix dispatch modes for a fixed
	/// deployment and wire placement. The trace ignores occurrence IDs,
	/// provenance, identities and barriers. MPI traffic remains unknown.
	/// # Errors
	/// Rejects unsupported dynamic effects or shared work/storage exhaustion.
	pub fn from_plan(plan: &RegionPlan, ledger: &BudgetLedger) -> Result<Self> {
		Self::from_operations(
			plan.instructions()
				.iter()
				.map(crate::Instruction::operation),
			ledger,
		)
	}

	pub(super) fn from_operations<'a>(
		operations: impl Iterator<Item = &'a Operation> + Clone,
		ledger: &BudgetLedger,
	) -> Result<Self> {
		const TRACE_HEADER_BYTES: u64 = 128;
		let (remaining_work, remaining_bytes) = ledger.remaining()?;
		let count_allowance = ledger.reserve_work_allowance(remaining_work)?;
		let max_tokens = remaining_bytes.saturating_sub(TRACE_HEADER_BYTES) / 16;
		let mut count = TraceWriter::Count {
			tokens: 0,
			work: 0,
			max_work: remaining_work,
			max_tokens,
		};
		write_plan_trace(operations.clone(), &mut count)?;
		let tokens = count.len();
		let TraceWriter::Count { work, .. } = count else {
			return Err(Error::Budget("communication trace state"));
		};
		count_allowance.commit(work)?;
		let bytes = tokens
			.checked_mul(16)
			.and_then(|payload| payload.checked_add(usize::try_from(TRACE_HEADER_BYTES).ok()?))
			.ok_or(Error::StorageLimit)?;
		let mut allowance = ledger.reserve(
			BudgetCategory::Candidate,
			work,
			u64::try_from(bytes).map_err(|_| Error::StorageLimit)?,
		)?;
		let mut storage = Vec::new();
		storage
			.try_reserve_exact(tokens)
			.map_err(|_| Error::Budget("communication trace allocation"))?;
		if storage
			.capacity()
			.checked_mul(std::mem::size_of::<u64>())
			.ok_or(Error::StorageLimit)?
			> bytes
		{
			return Err(Error::StorageLimit);
		}
		let mut writer = TraceWriter::Write(storage);
		write_plan_trace(operations, &mut writer)?;
		let TraceWriter::Write(tokens) = writer else {
			return Err(Error::Budget("communication trace state"));
		};
		let retained = tokens
			.capacity()
			.checked_mul(size_of::<u64>())
			.ok_or(Error::StorageLimit)?;
		allowance.shrink(
			u64::try_from(retained)
				.map_err(|_| Error::StorageLimit)?
				.checked_add(TRACE_HEADER_BYTES)
				.ok_or(Error::StorageLimit)?,
		)?;
		Ok(Self::Opaque(Arc::new(OpaqueTrace {
			tokens,
			_allowance: allowance,
		})))
	}
}

enum TraceWriter {
	Count {
		tokens: usize,
		work: u64,
		max_work: u64,
		max_tokens: u64,
	},
	Write(Vec<u64>),
}
impl TraceWriter {
	const fn len(&self) -> usize {
		match self {
			Self::Count { tokens, .. } => *tokens,
			Self::Write(tokens) => tokens.len(),
		}
	}
	fn count(&mut self, added_tokens: usize, added_work: u64) -> Result<()> {
		if let Self::Count {
			tokens,
			work,
			max_work,
			max_tokens,
		} = self
		{
			*tokens = tokens
				.checked_add(added_tokens)
				.filter(|next| u64::try_from(*next).is_ok_and(|n| n <= *max_tokens))
				.ok_or(Error::StorageLimit)?;
			*work = work
				.checked_add(added_work)
				.filter(|next| *next <= *max_work)
				.ok_or(Error::WorkLimit)?;
		}
		Ok(())
	}
	fn visit(&mut self) -> Result<()> {
		self.count(0, 1)
	}
	fn token(&mut self, value: u64) -> Result<()> {
		match self {
			Self::Count { .. } => self.count(1, 1)?,
			Self::Write(tokens) => {
				if tokens.len() >= tokens.capacity() {
					return Err(Error::StorageLimit);
				}
				tokens.push(value);
			}
		}
		Ok(())
	}
	fn matrix(&mut self, matrix: &NumericalOperator) -> Result<()> {
		let dim = matrix.dimension();
		let entries = if matrix.is_diagonal() {
			dim
		} else {
			dim.checked_mul(dim)
				.ok_or(Error::Budget("communication trace matrix"))?
		};
		if matches!(self, Self::Count { .. }) {
			let extra = entries
				.checked_mul(2)
				.ok_or(Error::Budget("communication trace matrix"))?;
			self.count(
				extra,
				u64::try_from(extra).map_err(|_| Error::Budget("communication trace matrix"))?,
			)?;
			return Ok(());
		}
		let view = matrix.view();
		if matrix.is_diagonal() {
			for index in 0..dim {
				let value = view[(index, index)];
				self.token(value.re.to_bits())?;
				self.token(value.im.to_bits())?;
			}
		} else {
			for col in 0..dim {
				for row in 0..dim {
					let value = view[(row, col)];
					self.token(value.re.to_bits())?;
					self.token(value.im.to_bits())?;
				}
			}
		}
		Ok(())
	}
}

fn write_plan_trace<'a>(
	operations: impl Iterator<Item = &'a Operation>,
	writer: &mut TraceWriter,
) -> Result<()> {
	writer.token(2)?; // Version 2 frames oracle bodies and records matrix dispatch mode.
	for operation in operations {
		write_operation_trace(operation, writer, 0)?;
	}
	Ok(())
}
fn trace_targets(writer: &mut TraceWriter, targets: &[QubitId]) -> Result<()> {
	writer.token(
		u64::try_from(targets.len()).map_err(|_| Error::Budget("communication trace targets"))?,
	)?;
	for target in targets {
		writer.token(
			u64::try_from(target.index())
				.map_err(|_| Error::Budget("communication trace targets"))?,
		)?;
	}
	Ok(())
}
fn trace_controls(writer: &mut TraceWriter, controls: &[Control]) -> Result<()> {
	writer.token(
		u64::try_from(controls.len()).map_err(|_| Error::Budget("communication trace controls"))?,
	)?;
	for control in controls {
		writer.token(
			u64::try_from(control.qubit().index())
				.map_err(|_| Error::Budget("communication trace controls"))?,
		)?;
		writer.token(u64::from(control.state() == ControlState::One))?;
	}
	Ok(())
}
const fn gate_tag(gate: &BoundGate) -> u64 {
	match gate {
		BoundGate::Id => 0,
		BoundGate::H => 1,
		BoundGate::X => 2,
		BoundGate::Y => 3,
		BoundGate::Z => 4,
		BoundGate::Swap => 5,
		BoundGate::S => 6,
		BoundGate::Sdg => 7,
		BoundGate::T => 8,
		BoundGate::Tdg => 9,
		BoundGate::Sx => 10,
		BoundGate::Sxdg => 11,
		BoundGate::Rx(_) => 12,
		BoundGate::Ry(_) => 13,
		BoundGate::Rz(_) => 14,
		BoundGate::Phase(_) => 15,
		BoundGate::U { .. } => 16,
	}
}
fn write_operation_trace(op: &Operation, writer: &mut TraceWriter, depth: usize) -> Result<()> {
	writer.visit()?;
	if depth > 64 {
		return Err(Error::Budget("communication trace oracle nesting"));
	}
	match op {
		Operation::Gate {
			gate: BoundGate::Id,
			..
		}
		| Operation::Barrier { .. } => {}
		Operation::Gate {
			gate,
			targets,
			controls,
		} => {
			writer.token(2)?;
			writer.token(gate_tag(gate))?;
			trace_targets(writer, targets)?;
			trace_controls(writer, controls)?;
			for parameter in gate.parameters() {
				writer.token(parameter.to_bits())?;
			}
		}
		Operation::GlobalPhase { radians, controls } => {
			writer.token(3)?;
			writer.token(radians.to_bits())?;
			trace_controls(writer, controls)?;
		}
		Operation::Numerical {
			matrix,
			targets,
			controls,
		} => {
			writer.token(4)?;
			trace_targets(writer, targets)?;
			trace_controls(writer, controls)?;
			writer.token(
				u64::try_from(matrix.dimension())
					.map_err(|_| Error::Budget("communication trace matrix"))?,
			)?;
			writer.token(u64::from(matrix.is_diagonal()))?;
			// The matrix alone selects native controls. Signed controls are encoded
			// above and on enclosing calls, so no expanded profile is needed here.
			let recipe = MatrixRecipe::new(matrix, &[])?;
			writer.token(u64::from(recipe.uses_native_controls()))?;
			writer.matrix(matrix)?;
		}
		Operation::Oracle {
			fragment,
			targets,
			controls,
		} => {
			writer.token(5)?;
			trace_targets(writer, targets)?;
			trace_controls(writer, controls)?;
			writer.token(u64::from(fragment.is_adjoint()))?;
			for child in fragment.operations() {
				write_operation_trace(
					child,
					writer,
					depth
						.checked_add(1)
						.ok_or(Error::Budget("communication trace oracle nesting"))?,
				)?;
			}
			// End the body explicitly. Identities and barriers consume visits but
			// emit no tokens, so the source child count cannot delimit the trace.
			writer.token(6)?;
		}
		Operation::Measure { .. }
		| Operation::Reset { .. }
		| Operation::Channel { .. }
		| Operation::Conditional { .. } => {
			return Err(Error::Unsupported("dynamic communication trace"));
		}
	}
	Ok(())
}
