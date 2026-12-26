//! Strictly target-free executable structured program stage.
use super::{MacroLocation, Program, ScalarValue, SourceMap, Verified, ssa, syntax};
use crate::LanguageError;
use quest_language::vm;
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StructuredResources {
	pub classical_bytes: usize,
	pub ir_bytes: usize,
	pub source_bytes: usize,
}
/// A block's quantum/effect occurrences remain distinct and ordered.
#[derive(Debug, Clone)]
pub struct BlockSchedule {
	pub block: ssa::BlockId,
	pub occurrences: Vec<usize>,
	pub dependencies: Vec<(usize, usize)>,
}
#[derive(Debug, Clone)]
pub struct Executable {
	pub(super) verified: Program<Verified>,
	pub(super) qubits: usize,
	pub(super) resources: StructuredResources,
	pub(super) schedules: Vec<BlockSchedule>,
	pub(super) dispatch: vm::PreparedDispatch,
}
impl Program<Executable> {
	#[must_use]
	pub const fn num_qubits(&self) -> usize {
		self.state.qubits
	}
	#[must_use]
	pub const fn ssa(&self) -> &ssa::VerifiedProgram {
		&self.state.verified.state.program
	}
	#[must_use]
	pub fn syntax(&self) -> &syntax::Module {
		&self.state.verified.state.syntax
	}
	#[must_use]
	pub fn exact_captures(&self) -> &std::collections::BTreeMap<usize, crate::Angle> {
		&self.state.verified.state.exact_captures
	}
	#[must_use]
	pub fn quantum_payloads(&self) -> &std::collections::BTreeMap<usize, crate::QuantumPayload> {
		&self.state.verified.state.payloads
	}
	#[must_use]
	pub fn oracle_captures(&self) -> &std::collections::BTreeMap<usize, crate::OracleFragment> {
		&self.state.verified.state.oracles
	}
	/// Iterate over quantum payloads reachable from the entry block.
	pub fn reachable_quantum_payloads(
		&self,
	) -> impl Iterator<Item = (usize, &crate::QuantumPayload)> {
		self.ssa().reachable_payloads().iter().filter_map(|id| {
			self.quantum_payloads()
				.get(id)
				.map(|payload| (*id, payload))
		})
	}
	/// Iterate over oracle fragments reachable from the entry block.
	pub fn reachable_oracles(&self) -> impl Iterator<Item = (usize, &crate::OracleFragment)> {
		self.ssa()
			.reachable_oracles()
			.iter()
			.filter_map(|id| self.oracle_captures().get(id).map(|oracle| (*id, oracle)))
	}
	#[must_use]
	pub fn captures(&self) -> &[ScalarValue] {
		&self.state.verified.state.captures
	}
	#[must_use]
	pub const fn sources(&self) -> &SourceMap {
		&self.state.verified.state.sources
	}
	#[must_use]
	pub fn locations(&self) -> &[MacroLocation] {
		&self.state.verified.state.locations
	}
	#[must_use]
	pub const fn resources(&self) -> StructuredResources {
		self.state.resources
	}
	#[must_use]
	pub const fn dispatch(&self) -> &vm::PreparedDispatch {
		&self.state.dispatch
	}
	#[must_use]
	pub fn schedules(&self) -> &[BlockSchedule] {
		&self.state.schedules
	}
	/// Active portable claim carried by this target-free executable.
	#[must_use]
	pub const fn claim(&self) -> &crate::PortableScopedClaim {
		self.state.verified.provenance().claim()
	}
	/// Full portable provenance carried by this target-free executable.
	#[must_use]
	pub const fn provenance(&self) -> &crate::PortableProvenance {
		self.state.verified.provenance()
	}
	/// Historical portable claims loaded from Artifact v5 (data, not live proofs).
	#[must_use]
	pub fn historical_claims(&self) -> &[crate::PortableClaimEntry] {
		self.state.verified.provenance().historical_claims()
	}
	/// Execute this strictly target-free portable program on any pure-Rust `QuantumBackend`.
	/// # Errors
	/// Rejects missing handlers, invalid runtime inputs, traps, resource exhaustion,
	/// or backend errors.
	pub fn execute<B: vm::QuantumBackend>(
		&self,
		backend: &mut B,
		inputs: &vm::RunInputs,
		limits: vm::InterpreterLimits,
	) -> Result<vm::RunOutput, vm::RuntimeError<B::Error>> {
		vm::Interpreter::new(limits).run_prepared(
			self.ssa(),
			self.dispatch(),
			backend,
			inputs,
			self.captures(),
		)
	}
	/// Transition back to `Program<Verified>` for specialization or further portable passes.
	#[must_use]
	pub fn into_verified(self) -> Program<Verified> {
		self.state.verified
	}
	/// Transition back to `Staged<Program<Verified>>` preserving unbroken portable provenance.
	#[must_use]
	pub fn into_staged(self) -> crate::Staged<Program<Verified>> {
		crate::Staged::from_verified(self.state.verified)
	}
	/// Enter strictly post-bind, strictly terminal pure-Rust target optimization.
	/// # Errors
	/// Rejects mismatched deployment, reachable channel on state-vector,
	/// global approximation, or exhausted admission budget.
	pub fn into_target_optimizer(
		self,
		options: crate::TargetOptions,
	) -> crate::Result<crate::TargetOptimizer<crate::StructuredOptimizerInput>> {
		crate::TargetOptimizer::from_executable(self, options)
	}
	pub(crate) fn into_verified_for_target(self) -> (Program<Verified>, StructuredResources) {
		(self.state.verified, self.state.resources)
	}
	pub(crate) const fn verified_ref(&self) -> &Program<Verified> {
		&self.state.verified
	}
	/// Source capabilities retained solely for provenance and exact binding history.
	#[must_use]
	pub fn embedded_regions(&self) -> &[Arc<crate::BoundRegion>] {
		&self.state.verified.state.embedded_origins
	}
	pub(crate) fn current_finite_origin(&self) -> Option<&crate::BoundRegion> {
		(self.ssa().snapshot() == self.state.verified.state.origin_snapshot)
			.then(|| self.finite_origin())
			.flatten()
	}
	/// Retained finite source, including binding obligations, occurrence spans and provenance.
	#[must_use]
	pub fn finite_origin(&self) -> Option<&crate::BoundRegion> {
		self.state.verified.state.origin.as_deref()
	}
}
pub(super) fn storage_size(ty: &ssa::Type) -> Result<usize, LanguageError> {
	match ty {
		ssa::Type::Scalar(scalar) => Ok(scalar.storage_bytes()),
		ssa::Type::Array {
			element,
			dimensions,
		} => dimensions
			.iter()
			.try_fold(element.storage_bytes(), |total, dimension| {
				total
					.checked_mul(*dimension)
					.ok_or(LanguageError::Budget("array storage"))
			}),
		ssa::Type::Qubit(count) => count
			.checked_mul(std::mem::size_of::<usize>())
			.ok_or(LanguageError::Budget("qubit storage")),
		ssa::Type::Memory | ssa::Type::Void => {
			Err(LanguageError::Unsupported("nonstorage slot type"))
		}
	}
}

pub(super) fn source_storage(sources: &SourceMap) -> Result<usize, LanguageError> {
	sources.iter().try_fold(0usize, |total, source| {
		total
			.checked_add(source.text().len())
			.and_then(|n| n.checked_add(source.name().len()))
			.and_then(|n| n.checked_add(1024))
			.ok_or(LanguageError::Budget("source accounting"))
	})
}
