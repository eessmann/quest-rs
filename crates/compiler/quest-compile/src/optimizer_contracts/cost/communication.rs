//! Ordered traces for communication whose cost cannot be predicted.
use crate::{
	BoundGate, BudgetCategory, BudgetLease, BudgetLedger, Control, ControlState, Error,
	NumericalOperator, Operation, QubitId, RegionPlan, Result,
	dispatch_recipe::{ForecastOperation, MatrixRecipe},
};
use std::sync::Arc;
mod calls;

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

	pub(crate) fn from_operations<'a>(
		operations: impl Iterator<Item = impl Into<ForecastOperation<'a>>> + Clone,
		ledger: &BudgetLedger,
	) -> Result<Self> {
		const TRACE_HEADER_BYTES: u64 = 128;
		let (_, remaining_bytes) = ledger.remaining()?;
		let max_tokens = remaining_bytes.saturating_sub(TRACE_HEADER_BYTES) / 16;
		let mut count = TraceWriter::Count {
			tokens: 0,
			work: 0,
			ledger,
			max_tokens,
			scratch: 0,
		};
		write_plan_trace(operations.clone(), &mut count)?;
		let tokens = count.len();
		let TraceWriter::Count { work, scratch, .. } = count else {
			return Err(Error::Budget("communication trace state"));
		};
		let bytes = tokens
			.checked_mul(16)
			.and_then(|payload| payload.checked_add(usize::try_from(TRACE_HEADER_BYTES).ok()?))
			.ok_or(Error::StorageLimit)?;
		let mut allowance = ledger.reserve(
			BudgetCategory::Candidate,
			work,
			u64::try_from(bytes.checked_add(scratch).ok_or(Error::StorageLimit)?)
				.map_err(|_| Error::StorageLimit)?,
		)?;
		let mut storage = Vec::new();
		storage
			.try_reserve_exact(tokens)
			.map_err(|_| Error::StorageLimit)?;
		if storage
			.capacity()
			.checked_mul(std::mem::size_of::<u64>())
			.ok_or(Error::StorageLimit)?
			> bytes
		{
			return Err(Error::StorageLimit);
		}
		let mut writer = TraceWriter::Write(
			storage,
			ReplayBudget {
				work: usize::try_from(work).map_err(|_| Error::WorkLimit)?,
				scratch,
			},
		);
		write_plan_trace(operations, &mut writer)?;
		let TraceWriter::Write(tokens, _) = writer else {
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

struct ReplayBudget {
	work: usize,
	scratch: usize,
}

enum TraceWriter<'a> {
	Count {
		tokens: usize,
		work: u64,
		ledger: &'a BudgetLedger,
		max_tokens: u64,
		scratch: usize,
	},
	Write(Vec<u64>, ReplayBudget),
}
impl TraceWriter<'_> {
	const fn len(&self) -> usize {
		match self {
			Self::Count { tokens, .. } => *tokens,
			Self::Write(tokens, _) => tokens.len(),
		}
	}
	fn count(&mut self, added_tokens: usize, added_work: u64) -> Result<()> {
		if let Self::Count {
			tokens,
			work,
			ledger,
			max_tokens,
			..
		} = self
		{
			ledger.charge_work(added_work)?;
			*tokens = tokens
				.checked_add(added_tokens)
				.filter(|next| u64::try_from(*next).is_ok_and(|n| n <= *max_tokens))
				.ok_or(Error::StorageLimit)?;
			*work = work.checked_add(added_work).ok_or(Error::WorkLimit)?;
		}
		Ok(())
	}
	fn visit(&mut self) -> Result<()> {
		self.count(0, 1)
	}
	fn token(&mut self, value: u64) -> Result<()> {
		match self {
			Self::Count { .. } => self.count(1, 1)?,
			Self::Write(tokens, _) => {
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
	operations: impl Iterator<Item = impl Into<ForecastOperation<'a>>>,
	writer: &mut TraceWriter<'_>,
) -> Result<()> {
	writer.token(2)?; // Version 2 frames oracle bodies and records matrix dispatch mode.
	for operation in operations {
		match operation.into() {
			ForecastOperation::Operation(op) => write_operation_trace(op, writer, 0)?,
			ForecastOperation::Call(call) => writer.call(call)?,
		}
	}
	Ok(())
}
impl TraceWriter<'_> {
	fn targets(&mut self, targets: impl ExactSizeIterator<Item = usize>) -> Result<()> {
		self.token(u64::try_from(targets.len()).map_err(|_| Error::WorkLimit)?)?;
		for target in targets {
			self.token(u64::try_from(target).map_err(|_| Error::WorkLimit)?)?;
		}
		Ok(())
	}
	fn controls(&mut self, controls: impl ExactSizeIterator<Item = (usize, bool)>) -> Result<()> {
		self.token(u64::try_from(controls.len()).map_err(|_| Error::WorkLimit)?)?;
		for (wire, positive) in controls {
			self.token(u64::try_from(wire).map_err(|_| Error::WorkLimit)?)?;
			self.token(u64::from(positive))?;
		}
		Ok(())
	}
	fn gate(
		&mut self,
		gate: &BoundGate,
		targets: impl ExactSizeIterator<Item = usize>,
		controls: impl ExactSizeIterator<Item = (usize, bool)>,
	) -> Result<()> {
		if !matches!(gate, BoundGate::Id) {
			self.token(2)?;
			self.token(gate_tag(gate))?;
			self.targets(targets)?;
			self.controls(controls)?;
			for parameter in gate.parameters() {
				self.token(parameter.to_bits())?;
			}
		}
		Ok(())
	}
	fn phase(
		&mut self,
		radians: f64,
		controls: impl ExactSizeIterator<Item = (usize, bool)>,
	) -> Result<()> {
		self.token(3)?;
		self.token(radians.to_bits())?;
		self.controls(controls)
	}
	fn operator(
		&mut self,
		matrix: &NumericalOperator,
		adjoint: bool,
		targets: impl ExactSizeIterator<Item = usize>,
		controls: impl ExactSizeIterator<Item = (usize, bool)>,
	) -> Result<()> {
		self.token(if adjoint { 7 } else { 4 })?;
		self.targets(targets)?;
		self.controls(controls)?;
		self.token(u64::try_from(matrix.dimension()).map_err(|_| Error::WorkLimit)?)?;
		self.token(u64::from(matrix.is_diagonal()))?;
		// Only the operator can authorize a native controlled kernel.
		self.token(u64::from(
			MatrixRecipe::new(matrix, &[])?.uses_native_controls(),
		))?;
		self.matrix(matrix)
	}
	fn open(&mut self, targets: &[QubitId], controls: &[Control], adjoint: bool) -> Result<()> {
		self.token(5)?;
		self.targets(wires(targets))?;
		self.controls(signs(controls))?;
		self.token(u64::from(adjoint))
	}
}

fn wires(targets: &[QubitId]) -> impl ExactSizeIterator<Item = usize> {
	targets.iter().map(|q| q.index())
}
fn signs(controls: &[Control]) -> impl ExactSizeIterator<Item = (usize, bool)> {
	controls
		.iter()
		.map(|c| (c.qubit().index(), c.state() == ControlState::One))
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
fn write_operation_trace(op: &Operation, writer: &mut TraceWriter<'_>, depth: usize) -> Result<()> {
	writer.visit()?;
	if depth > 64 {
		return Err(Error::Budget("communication trace oracle nesting"));
	}
	match op {
		Operation::Barrier { .. } => {}
		Operation::Gate {
			gate,
			targets,
			controls,
		} => writer.gate(gate, wires(targets), signs(controls))?,
		Operation::GlobalPhase { radians, controls } => writer.phase(*radians, signs(controls))?,
		Operation::Numerical {
			matrix,
			targets,
			controls,
		} => writer.operator(matrix, false, wires(targets), signs(controls))?,
		Operation::Oracle {
			fragment,
			targets,
			controls,
		} => {
			writer.open(targets, controls, fragment.is_adjoint())?;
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
