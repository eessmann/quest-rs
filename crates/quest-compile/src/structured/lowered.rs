//! Lowered and executable structured program stages.
use super::{
	CompileLimits, LanguageError, MacroLocation, Program, ScalarValue, SourceMap, Verified, ssa,
	syntax,
};
use crate::diagnostics::language_failure;
use std::sync::Arc;

/// Verified SSA with a checked register width.
#[derive(Debug, Clone)]
pub struct Lowered {
	pub(super) verified: Program<Verified>,
	pub(super) qubits: usize,
}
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
	pub(super) dispatch: quest_language::vm::PreparedDispatch,
}
impl Program<Lowered> {
	/// Validate scheduling and account for source, IR and classical storage.
	///
	/// # Errors
	/// Rejects accounting overflow, budget exhaustion or allocation failure.
	pub fn plan(self) -> Result<Program<Executable>, LanguageError> {
		let sources = self.state.verified.state.sources.clone();
		self.plan_inner().map_err(|error| {
			LanguageError::Diagnostic(Box::new(
				error.into_diagnostic(quest_language::Stage::Preparation, sources),
			))
		})
	}

	#[expect(
		clippy::too_many_lines,
		reason = "Account IR, sources, schedules and reusable dispatch together"
	)]
	fn plan_inner(self) -> Result<Program<Executable>, LanguageError> {
		let limits = CompileLimits::default();
		let source_bytes = source_storage(&self.state.verified.state.sources)?;
		let classical_bytes =
			self.state
				.verified
				.state
				.program
				.slots()
				.iter()
				.try_fold(0usize, |total, slot| {
					total
						.checked_add(storage_size(&slot.ty)?)
						.ok_or(LanguageError::Budget("classical storage"))
				})?;
		if classical_bytes > limits.storage_bytes {
			return Err(LanguageError::Budget("classical storage"));
		}
		let extra_storage = self
			.state
			.verified
			.extra_storage(&mut quest_language::quantum::RetainedStorage::default())?;
		let mut ir_bytes = self
			.state
			.verified
			.state
			.retained_ir
			.checked_add(extra_storage)
			.and_then(|n| {
				n.checked_add(std::mem::size_of_val(
					self.state.verified.state.captures.as_ref(),
				))
			})
			.and_then(|n| {
				n.checked_add(std::mem::size_of_val(
					self.state.verified.state.locations.as_ref(),
				))
			})
			.ok_or(LanguageError::Budget("frontend storage"))?;
		for location in self.state.verified.state.locations.iter() {
			ir_bytes = ir_bytes
				.checked_add(location.file.capacity())
				.ok_or(LanguageError::Budget("source locations"))?;
		}
		let schedule_bytes = self.state.verified.state.program.blocks().iter().try_fold(
			0usize,
			|total, block| {
				block
					.instructions
					.iter()
					.try_fold(total, |total, instruction| {
						instruction
							.accesses
							.len()
							.checked_add(1)
							.and_then(|n| n.checked_mul(64))
							.and_then(|n| n.checked_add(128))
							.and_then(|n| total.checked_add(n))
							.ok_or(LanguageError::Budget("quantum schedule"))
					})
			},
		)?;
		ir_bytes = ir_bytes
			.checked_add(schedule_bytes)
			.ok_or(LanguageError::Budget("quantum schedules"))?;
		if ir_bytes > limits.storage_bytes
			|| source_bytes > syntax::ParseLimits::default().source_bytes
		{
			return Err(LanguageError::Budget("source and IR storage"));
		}
		let mut schedules = Vec::new();
		schedules
			.try_reserve(self.state.verified.state.program.blocks().len())
			.map_err(|_| LanguageError::Budget("schedule allocation"))?;
		for block in self.state.verified.state.program.blocks() {
			let dag = block.quantum_dag();
			let occurrences = dag.nodes.iter().map(|node| node.instruction).collect();
			let dependencies = dag
				.nodes
				.iter()
				.flat_map(|node| {
					node.predecessors
						.iter()
						.map(move |predecessor| (*predecessor, node.instruction))
				})
				.collect();
			schedules.push(BlockSchedule {
				block: block.id,
				occurrences,
				dependencies,
			});
		}
		if ir_bytes > limits.storage_bytes {
			return Err(LanguageError::Budget("IR storage"));
		}
		let dispatch = quest_language::vm::prepare_dispatch(
			&self.state.verified.state.program,
			&self.state.verified.state.captures,
			quest_language::vm::InterpreterLimits::default(),
		)
		.map_err(|error| {
			LanguageError::Diagnostic(Box::new(language_failure(
				quest_language::Stage::Preparation,
				self.state.verified.state.sources.clone(),
				quest_language::diagnostic::LanguageFailureKind::RuntimeValue,
				error.to_string(),
			)))
		})?;
		ir_bytes = ir_bytes
			.checked_add(dispatch.retained_bytes())
			.filter(|bytes| *bytes <= limits.storage_bytes)
			.ok_or(LanguageError::Budget("prepared dispatch storage"))?;
		Ok(Program {
			state: Executable {
				qubits: self.state.qubits,
				verified: self.state.verified,
				resources: StructuredResources {
					classical_bytes,
					ir_bytes,
					source_bytes,
				},
				schedules,
				dispatch,
			},
		})
	}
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
	pub const fn dispatch(&self) -> &quest_language::vm::PreparedDispatch {
		&self.state.dispatch
	}
	#[must_use]
	pub fn schedules(&self) -> &[BlockSchedule] {
		&self.state.schedules
	}
}
fn storage_size(ty: &ssa::Type) -> Result<usize, LanguageError> {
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

impl Program<Executable> {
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
