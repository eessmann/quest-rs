//! Immutable coherent fragments. Calls retain their identity through planning.
use super::{
	BoundGate, BoundRegion, Control, Error, Operation, ProgramLimits, QuantumRegionBuilder,
	QubitId, Result,
};
use crate::matrix::MatrixPolicy;
use std::{collections::BTreeSet, sync::Arc};

#[derive(Debug)]
struct OracleBody {
	qubits: usize,
	tolerance: f64,
	operations: Box<[Operation]>,
	queries: usize,
	depth: usize,
	walk_bytes: usize,
	walk_work: usize,
}

/// Shared coherent circuit data with an explicit numerical adjoint view.
///
/// Per-matrix admission is not a unitarity bound for the composed fragment.
/// Numerical data never acquire exact cancellation or inverse privileges.
#[derive(Debug, Clone)]
pub struct OracleFragment {
	body: Arc<OracleBody>,
	adjoint: bool,
}
/// A bound body awaiting explicit numerical matrix admission policy.
#[derive(Debug)]
pub struct NeedsOracleTolerance;
/// A checked finite tolerance; this is configuration, not composed-unitary evidence.
#[derive(Debug)]
pub struct OracleTolerance {
	value: f64,
}
/// Consuming builder for immutable coherent oracle publication.
#[derive(Debug)]
pub struct OracleBuilder<State = NeedsOracleTolerance> {
	program: BoundRegion,
	matrix_policy: MatrixPolicy,
	state: State,
}
impl<State> OracleBuilder<State> {
	#[must_use]
	pub const fn matrix_policy(mut self, policy: MatrixPolicy) -> Self {
		self.matrix_policy = policy;
		self
	}
}
impl OracleBuilder<NeedsOracleTolerance> {
	/// Select the per-matrix admission tolerance explicitly.
	/// # Errors
	/// Rejects negative and nonfinite tolerances.
	pub fn matrix_tolerance(self, tolerance: f64) -> Result<OracleBuilder<OracleTolerance>> {
		if !tolerance.is_finite() || tolerance < 0.0 {
			return Err(Error::NonFinite);
		}
		Ok(OracleBuilder {
			program: self.program,
			matrix_policy: self.matrix_policy,
			state: OracleTolerance { value: tolerance },
		})
	}
}
impl OracleBuilder<OracleTolerance> {
	/// Check every numerical matrix and freeze the coherent body.
	/// # Errors
	/// Rejects effects, failed numerical admissions and exhausted budgets.
	pub fn build(self) -> Result<OracleFragment> {
		OracleFragment::freeze(self.program, self.state.value, self.matrix_policy)
	}
}
impl OracleFragment {
	/// Start consuming construction from an already bound program.
	#[must_use]
	pub fn builder(program: BoundRegion) -> OracleBuilder {
		OracleBuilder {
			program,
			matrix_policy: MatrixPolicy::default(),
			state: NeedsOracleTolerance,
		}
	}
	/// Freeze a bound, effect-free program in its admitted execution order.
	/// `tolerance` applies separately to each numerical matrix, not to the body.
	///
	/// # Errors
	/// Rejects effects, failed matrix admissions and excessive nesting or counts.
	pub fn from_program(
		program: BoundRegion,
		tolerance: f64,
		policy: MatrixPolicy,
	) -> Result<Self> {
		Self::builder(program)
			.matrix_policy(policy)
			.matrix_tolerance(tolerance)?
			.build()
	}
	/// Admit a standalone coherent body in the supplied order, with no
	/// source snapshot or claim about another circuit. All wires must share
	/// an owner and lie within the local width. The program limits bound
	/// retained storage and the matrix policy bounds each unitarity check.
	///
	/// # Errors
	/// Rejects invalid operands, effects, invalid tolerances, failed matrix
	/// admissions, excessive nesting and exhausted storage limits.
	pub fn from_operations(
		qubits: usize,
		operations: Vec<Operation>,
		limits: ProgramLimits,
		tolerance: f64,
		policy: MatrixPolicy,
	) -> Result<Self> {
		if !tolerance.is_finite() || tolerance < 0.0 {
			return Err(Error::NonFinite);
		}
		let storage = QuantumRegionBuilder::oracle_storage(qubits, &operations, limits)?;
		Self::freeze_parts(
			qubits,
			storage.walk_bytes,
			storage.walk_work,
			operations,
			tolerance,
			policy,
		)
	}
	fn freeze(program: BoundRegion, tolerance: f64, policy: MatrixPolicy) -> Result<Self> {
		Self::freeze_parts(
			program.num_qubits(),
			program.storage_walk_bytes(),
			program.storage_walk_work(),
			program
				.instructions
				.into_iter()
				.map(|i| i.operation)
				.collect(),
			tolerance,
			policy,
		)
	}
	fn freeze_parts(
		qubits: usize,
		walk_bytes: usize,
		walk_work: usize,
		operations: Vec<Operation>,
		tolerance: f64,
		policy: MatrixPolicy,
	) -> Result<Self> {
		let mut queries = 1usize;
		let mut depth = 1usize;
		for operation in &operations {
			match operation {
				Operation::Gate { .. }
				| Operation::GlobalPhase { .. }
				| Operation::Barrier { .. } => {}
				Operation::Numerical { matrix, .. } => {
					matrix.check_unitary(tolerance, policy)?;
				}
				Operation::Oracle { fragment, .. } => {
					queries = queries
						.checked_add(fragment.query_count())
						.ok_or(Error::Budget("oracle queries"))?;
					depth = depth.max(
						fragment
							.body
							.depth
							.checked_add(1)
							.ok_or(Error::Budget("oracle nesting"))?,
					);
				}
				_ => return Err(Error::NotUnitary),
			}
		}
		if depth > 64 {
			return Err(Error::Budget("oracle nesting"));
		}
		Ok(Self {
			body: Arc::new(OracleBody {
				qubits,
				walk_bytes: walk_bytes.saturating_add(super::storage::INDEX_BYTES),
				walk_work: walk_work.saturating_add(1),
				tolerance,
				operations: operations.into_boxed_slice(),
				queries,
				depth,
			}),
			adjoint: false,
		})
	}
	#[must_use]
	/// Numerical admission configuration; never an exact-unitary witness.
	pub fn admission_tolerance(&self) -> f64 {
		self.body.tolerance
	}
	#[must_use]
	pub fn num_qubits(&self) -> usize {
		self.body.qubits
	}
	/// Number of calls including this body and its nested oracle occurrences.
	#[must_use]
	pub fn query_count(&self) -> usize {
		self.body.queries
	}
	/// Scratch bound for this body, all nested bodies and their matrix identities.
	#[must_use]
	pub fn storage_walk_bytes(&self) -> usize {
		self.body.walk_bytes
	}
	/// Bound visits using the admitted body graph, without expanding shared calls.
	#[must_use]
	pub fn storage_walk_work(&self) -> usize {
		self.body.walk_work
	}
	/// Retained bytes across shared oracle bodies and their matrix allocations.
	/// Each body retains metadata for every operand and operation.
	/// # Errors
	/// Rejects storage arithmetic overflow.
	pub fn shared_storage_bytes<'a>(
		fragments: impl IntoIterator<Item = &'a Self>,
	) -> Result<usize> {
		super::RetainedStorage::default().measure(|storage| {
			fragments.into_iter().try_fold(0usize, |total, fragment| {
				total
					.checked_add(storage.oracle(fragment)?)
					.ok_or(Error::Budget("oracle storage"))
			})
		})
	}
	pub(super) fn storage_identity(&self) -> usize {
		Arc::as_ptr(&self.body).addr()
	}
	pub(super) fn body_storage_bytes(&self) -> Result<usize> {
		self.operations()
			.len()
			.checked_mul(size_of::<Operation>())
			.and_then(|n| n.checked_add(size_of::<OracleBody>()))
			.ok_or(Error::Budget("oracle storage"))
	}
	/// Original immutable body. Local qubit indices define the ordered interface.
	#[must_use]
	pub fn operations(&self) -> &[Operation] {
		&self.body.operations
	}
	#[must_use]
	pub const fn is_adjoint(&self) -> bool {
		self.adjoint
	}
	#[must_use]
	pub fn adjoint(&self) -> Self {
		Self {
			body: Arc::clone(&self.body),
			adjoint: !self.adjoint,
		}
	}
	#[must_use]
	pub fn shares_storage_with(&self, other: &Self) -> bool {
		Arc::ptr_eq(&self.body, &other.body)
	}
	/// Remap one body layer, retaining nested calls. Adjoint reverses execution
	/// order, conjugates numerical matrices and negates controlled global phase.
	///
	/// # Errors
	/// Rejects arity, foreign/duplicate operands and numerical allocation failure.
	pub fn decompose(
		&self,
		targets: &[QubitId],
		controls: &[Control],
		policy: MatrixPolicy,
	) -> Result<Vec<Operation>> {
		self.check_operands(targets, controls)?;
		let mut output = Vec::new();
		output
			.try_reserve_exact(self.body.operations.len())
			.map_err(|_| Error::Budget("oracle decomposition"))?;
		for position in 0..self.body.operations.len() {
			let index = if self.adjoint {
				self.body
					.operations
					.len()
					.checked_sub(position.saturating_add(1))
					.ok_or(Error::InvalidId)?
			} else {
				position
			};
			let operation = self.body.operations.get(index).ok_or(Error::InvalidId)?;
			let mapped = super::model::remap_operands(operation.operands(), targets, controls)?;
			output.push(match operation {
				Operation::Gate { gate, .. } => Operation::Gate {
					gate: if self.adjoint {
						gate.adjoint()
					} else {
						gate.clone()
					},
					targets: mapped.targets,
					controls: mapped.controls,
				},
				Operation::GlobalPhase { radians, .. } => Operation::GlobalPhase {
					radians: if self.adjoint { -*radians } else { *radians },
					controls: mapped.controls,
				},
				Operation::Numerical { matrix, .. } => Operation::Numerical {
					matrix: if self.adjoint {
						matrix.conjugate_transpose(policy)?
					} else {
						matrix.clone()
					},
					targets: mapped.targets,
					controls: mapped.controls,
				},
				Operation::Oracle { fragment, .. } => Operation::Oracle {
					fragment: if self.adjoint {
						fragment.adjoint()
					} else {
						fragment.clone()
					},
					targets: mapped.targets,
					controls: mapped.controls,
				},
				Operation::Barrier { .. } => Operation::Barrier {
					qubits: mapped.scope(),
				},
				_ => return Err(Error::NotUnitary),
			});
		}
		Ok(output)
	}
	/// # Errors
	/// Rejects invalid semantic candidates, incompatible interfaces, and configured resource limits.
	pub fn check_operands(&self, targets: &[QubitId], controls: &[Control]) -> Result<()> {
		if targets.len() != self.num_qubits() {
			return Err(Error::Arity {
				expected: self.num_qubits(),
				actual: targets.len(),
			});
		}
		let owner = targets.first().ok_or(Error::InvalidId)?.owner;
		let mut seen = BTreeSet::new();
		for q in targets
			.iter()
			.copied()
			.chain(controls.iter().map(|c| c.qubit()))
		{
			if q.owner != owner {
				return Err(Error::InvalidId);
			}
			if !seen.insert(q) {
				return Err(Error::DuplicateOperand);
			}
		}
		Ok(())
	}
}
impl BoundGate {
	/// Numerical adjoint, without a symbolic inverse/cancellation claim.
	#[must_use]
	pub const fn adjoint(&self) -> Self {
		match self {
			Self::S => Self::Sdg,
			Self::Sdg => Self::S,
			Self::T => Self::Tdg,
			Self::Tdg => Self::T,
			Self::Sx => Self::Sxdg,
			Self::Sxdg => Self::Sx,
			Self::Rx(a) => Self::Rx(-*a),
			Self::Ry(a) => Self::Ry(-*a),
			Self::Rz(a) => Self::Rz(-*a),
			Self::Phase(a) => Self::Phase(-*a),
			Self::U { theta, phi, lambda } => Self::U {
				theta: -*theta,
				phi: -*lambda,
				lambda: -*phi,
			},
			Self::Id => Self::Id,
			Self::X => Self::X,
			Self::Y => Self::Y,
			Self::Z => Self::Z,
			Self::H => Self::H,
			Self::Swap => Self::Swap,
		}
	}
}
