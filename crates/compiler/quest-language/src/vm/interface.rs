//! Public backend trait, request descriptors, classical IO values, and interpreter limits.
use super::{DispatchId, Fault, RuntimeCause, RuntimeContext, RuntimeError, classical_matches};
use crate::{GateKind, classical::ScalarValue, ssa};
use std::{
	collections::{BTreeMap, btree_map::Entry},
	error::Error as StdError,
};

/// One signed quantum control in semantic operand order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QuantumControl {
	pub qubit: usize,
	pub positive: bool,
}

/// A fully checked built-in gate request.
#[derive(Debug, Clone, Copy)]
pub struct GateRequest<'a> {
	pub gate: GateKind,
	pub parameters: &'a [f64],
	pub targets: &'a [usize],
	pub controls: &'a [QuantumControl],
	pub inverse: bool,
}

/// A checked matrix from this program's capture bank.
///
/// The capture index belongs to this verified program. Inherited controls
/// precede local controls. The first target is the least significant matrix
/// bit. An empty target list means a scalar on the selected subspace.
/// Leave all other sectors unchanged, including their relative phases.
///
/// An adjoint applies the conjugate transpose of the borrowed operator.
/// Preserve its gain. Only the operator's own unitary evidence can justify
/// a kernel that requires numerical unitarity.
#[derive(Debug, Clone, Copy)]
pub struct MatrixRequest<'a> {
	pub capture: usize,
	pub matrix: &'a crate::NumericalOperator,
	pub targets: &'a [usize],
	pub controls: &'a [QuantumControl],
	pub adjoint: bool,
}

/// Apply a borrowed matrix in its requested direction.
pub type MatrixHandler<B> =
	fn(&mut B, MatrixRequest<'_>) -> Result<(), <B as QuantumBackend>::Error>;

/// A checked Kraus channel and its ordered target wires.
///
/// The capture index belongs to this verified program. The first target
/// is the least significant matrix bit. Apply every operator to the same
/// incoming density matrix and sum the resulting contributions. The channel
/// retains the tolerance used for its completeness check.
#[derive(Debug, Clone, Copy)]
pub struct ChannelRequest<'a> {
	pub capture: usize,
	pub channel: &'a crate::KrausChannel,
	pub targets: &'a [usize],
}

/// Apply a borrowed channel to the ordered targets.
pub type ChannelHandler<B> =
	fn(&mut B, ChannelRequest<'_>) -> Result<(), <B as QuantumBackend>::Error>;

/// A retained oracle request; the backend resolves only the local capture ID.
#[derive(Debug, Clone, Copy)]
pub struct OracleRequest<'a> {
	pub capture: usize,
	pub targets: &'a [usize],
	pub controls: &'a [QuantumControl],
	pub adjoint: bool,
}

/// Apply the captured matrix or channel to ordered wires, with matrix controls first.
pub type PayloadHandler<B> =
	fn(&mut B, usize, &[usize]) -> Result<(), <B as QuantumBackend>::Error>;

/// Apply one captured oracle with its resolved controls and adjoint.
pub type OracleHandler<B> =
	fn(&mut B, OracleRequest<'_>) -> Result<(), <B as QuantumBackend>::Error>;

/// Native-independent quantum operations required by the interpreter.
///
/// The interpreter checks required handlers before the first effect. A failed
/// run leaves backend state unspecified. Only successful `measure` and `reset`
/// requests count toward the progress reported on success or failure.
pub trait QuantumBackend {
	type Error: StdError + Send + Sync + 'static;

	/// Handler for matrices in a checked routine program. Both direct and
	/// prepared execution supply actual operands on each visit.
	const MATRIX: Option<MatrixHandler<Self>> = None;
	/// Handler for channels in a checked routine program. A vector-only
	/// backend leaves this unset so admission fails before any effects,
	/// even when the channel appears only in an unchosen branch.
	const CHANNEL: Option<ChannelHandler<Self>> = None;
	/// Handler for numerical payloads identified by a program-local capture index.
	const PAYLOAD: Option<PayloadHandler<Self>> = None;
	/// Handler for retained oracle calls.
	const ORACLE: Option<OracleHandler<Self>> = None;

	/// Apply the current gate request. A dispatch ID identifies one prepared
	/// lane within its publication. A late-bound lane can be visited with
	/// different wires, parameters and directions. Use the supplied request
	/// on every visit, even when reusing resources associated with the ID.
	/// # Errors
	/// Returns the backend error if the gate fails.
	fn apply_prepared_gate(
		&mut self,
		_id: DispatchId,
		request: GateRequest<'_>,
	) -> Result<(), Self::Error> {
		self.apply_gate(request)
	}
	/// # Errors
	/// Returns the backend error if the gate fails.
	fn apply_gate(&mut self, request: GateRequest<'_>) -> Result<(), Self::Error>;
	/// # Errors
	/// Returns the backend error if measurement fails.
	fn measure(&mut self, qubit: usize) -> Result<bool, Self::Error>;
	/// # Errors
	/// Returns the backend error if reset fails.
	fn reset(&mut self, qubit: usize) -> Result<(), Self::Error>;
	/// # Errors
	/// Returns the backend error if the barrier fails.
	fn barrier(&mut self, qubits: &[usize]) -> Result<(), Self::Error>;
}

/// Optional operations admitted for this particular checked owner.
/// Both successors count, even when one is never taken on this run.
pub(super) struct Handlers<'a, B: QuantumBackend, M = MatrixHandler<B>> {
	pub program: &'a ssa::VerifiedRoutineProgram,
	pub matrix: Option<M>,
	pub channel: Option<ChannelHandler<B>>,
}

impl<'a, B: QuantumBackend> Handlers<'a, B> {
	pub fn admit(program: &'a ssa::VerifiedRoutineProgram) -> Result<Self, RuntimeError<B::Error>> {
		let required = program.requirements();
		Self::required(program, required.matrix(), required.channel())
	}

	pub fn finite(
		call: &'a crate::routine::BoundInvocation,
	) -> Result<Self, RuntimeError<B::Error>> {
		let symbolic = call.symbolic();
		let definition = crate::routine::inspect::invocation(symbolic);
		Self::required(
			definition.owner(),
			symbolic.repeat().get() != 0 && definition.matrix_required,
			false,
		)
	}

	fn required(
		program: &'a ssa::VerifiedRoutineProgram,
		matrix: bool,
		channel: bool,
	) -> Result<Self, RuntimeError<B::Error>> {
		if matrix && B::MATRIX.is_none() {
			return Err(Fault::bare(RuntimeCause::Unsupported("matrix")).finish());
		}
		if channel && B::CHANNEL.is_none() {
			return Err(Fault::bare(RuntimeCause::Unsupported("channel")).finish());
		}
		Ok(Self {
			program,
			matrix: B::MATRIX,
			channel: B::CHANNEL,
		})
	}
}

/// Owned classical input or output, including nested fixed arrays.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum ClassicalValue {
	Scalar(ScalarValue),
	Array(Vec<Self>),
}
impl ClassicalValue {
	/// Check the complete scalar type or nested fixed array shape without allocation.
	#[must_use]
	pub fn matches_type(&self, ty: &ssa::Type) -> bool {
		classical_matches(self, ty)
	}

	#[must_use]
	pub const fn as_scalar(&self) -> Option<&ScalarValue> {
		if let Self::Scalar(value) = self {
			Some(value)
		} else {
			None
		}
	}
	#[must_use]
	pub fn as_array(&self) -> Option<&[Self]> {
		if let Self::Array(values) = self {
			Some(values)
		} else {
			None
		}
	}
}

/// Caller-owned classical inputs, matched by exact interface name.
#[derive(Debug, Clone, Default)]
pub struct RunInputs {
	values: BTreeMap<String, ClassicalValue>,
}

/// Immutable inputs checked once for one verified program, including a whole batch.
#[doc(hidden)]
pub struct AdmittedInputs<'a> {
	pub(super) snapshot: ssa::SnapshotId,
	pub(super) inputs: &'a RunInputs,
}

impl RunInputs {
	pub(super) fn admit_slots<E>(
		&self,
		slots: &[ssa::Slot<impl Copy>],
		snapshot: ssa::SnapshotId,
		locate: impl FnOnce(
			ssa::SlotId,
		) -> Option<(
			ssa::BlockId,
			ssa::RegionId,
			usize,
			Option<crate::SourceSpan>,
		)>,
	) -> Result<AdmittedInputs<'_>, RuntimeError<E>> {
		let declared = slots
			.iter()
			.filter(|slot| slot.interface == ssa::Interface::Input);
		let mut count = 0usize;
		for slot in declared.clone() {
			count = count.saturating_add(1);
			let cause = match self.get(&slot.name) {
				None => RuntimeCause::MissingInput(slot.name.clone()),
				Some(value) if !value.matches_type(&slot.ty) => {
					RuntimeCause::InputType(slot.name.clone())
				}
				Some(_) => continue,
			};
			// Only the rejection path needs to find the declaration's source occurrence.
			let mut error = Fault::bare(cause);
			if let Some((block, region, index, span)) = locate(slot.id) {
				error.block = Some(block);
				error.instruction = Some(index);
				error.span = span;
				error.context.push(RuntimeContext { region, block });
			}
			return Err((*error).finish());
		}
		// Verified interface names are unique, so only surplus names need a search.
		if self.values.len() > count
			&& let Some(name) = self
				.values
				.keys()
				.find(|name| !declared.clone().any(|slot| slot.name == **name))
		{
			return Err((*Fault::bare(RuntimeCause::UnexpectedInput(name.clone()))).finish());
		}
		Ok(AdmittedInputs {
			snapshot,
			inputs: self,
		})
	}

	/// Borrow all named inputs in deterministic name order.
	pub fn iter(&self) -> impl Iterator<Item = (&str, &ClassicalValue)> {
		self.values
			.iter()
			.map(|(name, value)| (name.as_str(), value))
	}
	/// Add one input without replacing an existing value.
	///
	/// # Errors
	/// Returns an error for duplicate input names.
	pub fn insert(
		&mut self,
		name: impl Into<String>,
		value: ClassicalValue,
	) -> Result<(), InputError> {
		let name = name.into();
		match self.values.entry(name) {
			Entry::Vacant(entry) => {
				entry.insert(value);
				Ok(())
			}
			Entry::Occupied(entry) => Err(InputError::Duplicate(entry.key().clone())),
		}
	}
	#[must_use]
	pub fn get(&self, name: &str) -> Option<&ClassicalValue> {
		self.values.get(name)
	}
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum InputError {
	#[error("duplicate runtime input {0}")]
	Duplicate(String),
}

/// Per-run hard limits. Every block, instruction, terminator, call and expanded
/// gate application consumes the step budget.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InterpreterLimits {
	pub steps: usize,
	pub call_frames: usize,
	pub storage_bytes: usize,
}
impl Default for InterpreterLimits {
	fn default() -> Self {
		Self {
			steps: 10_000_000,
			call_frames: 64,
			storage_bytes: 64 * 1024 * 1024,
		}
	}
}

/// Outputs and per-qubit progress from one successful run.
#[derive(Debug, Clone, PartialEq)]
pub struct RunOutput {
	pub outputs: BTreeMap<String, ClassicalValue>,
	/// Successful measurements, excluding any internal to a reset.
	pub completed_measurements: usize,
	/// Successful resets, one per qubit regardless of implementation.
	pub completed_resets: usize,
	pub allocated_qubits: usize,
	pub steps: usize,
}
