//! Verified SSA stage, classical optimization hooks, and lowering entry point.
use super::{
	BlockSchedule, CompilationEvidence, CompileLimits, Executable, FiniteSourceEvidence,
	InputSpecialization, MacroLocation, Program, ScalarValue, SourceMap, StructuredResources,
	lowered::{source_storage, storage_size},
	ssa, storage, syntax,
};
use crate::{LanguageError, diagnostics::language_failure};
use std::sync::Arc;

/// Crate-private compiled payload transferred into `TargetProgram`.
pub struct CompiledTargetParts {
	pub(crate) qubits: usize,
	pub(crate) ssa: ssa::VerifiedProgram,
	pub(crate) captures: Arc<[ScalarValue]>,
	pub(crate) payloads: Arc<std::collections::BTreeMap<usize, crate::QuantumPayload>>,
	pub(crate) oracles: Arc<std::collections::BTreeMap<usize, crate::OracleFragment>>,
	pub(crate) sources: SourceMap,
	pub(crate) locations: Arc<[MacroLocation]>,
	pub(crate) resources: StructuredResources,
	pub(crate) schedules: Vec<BlockSchedule>,
	pub(crate) dispatch: quest_language::vm::PreparedDispatch,
}

/// SSA has independent ownership, dominance, signature and effect verification.
#[derive(Debug, Clone)]
pub struct Verified {
	pub(super) walk: storage::StorageWalk,
	pub(super) program: ssa::VerifiedProgram,
	pub(super) origin_snapshot: ssa::SnapshotId,
	pub(super) provenance: crate::PortableProvenance,
	pub(super) origin: Option<Arc<crate::BoundRegion>>,
	pub(super) embedded_origins: Vec<Arc<crate::BoundRegion>>,
	pub(super) artifact_sources: Vec<FiniteSourceEvidence>,
	pub(super) artifact_publishers: Vec<ssa::SnapshotId>,
	pub(super) compilation_evidence: Vec<CompilationEvidence>,
	pub(super) specializations: Vec<InputSpecialization>,
	pub(super) syntax: Arc<syntax::Module>,
	pub(super) captures: Arc<[ScalarValue]>,
	pub(super) exact_captures: Arc<std::collections::BTreeMap<usize, crate::Angle>>,
	pub(super) payloads: Arc<std::collections::BTreeMap<usize, crate::QuantumPayload>>,
	pub(super) oracles: Arc<std::collections::BTreeMap<usize, crate::OracleFragment>>,
	pub(super) sources: SourceMap,
	pub(super) locations: Arc<[MacroLocation]>,
	pub(super) retained_ir: usize,
}
impl Program<Verified> {
	/// Loaded finite histories preserve provenance but have no live edge lists.
	pub(crate) fn finite_origins(&self) -> Option<impl Iterator<Item = &crate::BoundRegion>> {
		self.state.artifact_sources.is_empty().then(|| {
			self.state
				.origin
				.iter()
				.chain(&self.state.embedded_origins)
				.map(AsRef::as_ref)
		})
	}

	pub(crate) fn current_finite_origin(&self) -> Option<&crate::BoundRegion> {
		self.state
			.origin
			.as_deref()
			.filter(|_| self.ssa().snapshot() == self.state.origin_snapshot)
	}

	pub(crate) fn transform_ssa<R, E>(
		mut self,
		transform: impl FnOnce(ssa::VerifiedProgram) -> Result<(ssa::VerifiedProgram, R), E>,
	) -> Result<(Self, R), E>
	where
		E: From<LanguageError>,
	{
		let old_bytes = self
			.state
			.program
			.retained_bytes()
			.map_err(LanguageError::from)?;
		let (program, report) = transform(self.state.program)?;
		let new_bytes = program.retained_bytes().map_err(LanguageError::from)?;
		self.state.retained_ir = self
			.state
			.retained_ir
			.checked_sub(old_bytes)
			.and_then(|bytes| bytes.checked_add(new_bytes))
			.ok_or_else(|| {
				LanguageError::Diagnostic(Box::new(
					LanguageError::Budget("optimized IR accounting").into_diagnostic(
						quest_language::Stage::Optimization,
						self.state.sources.clone(),
					),
				))
			})?;
		self.state.program = program;
		Ok((self, report))
	}
	/// Active portable provenance carried alongside this verified SSA stage.
	#[must_use]
	pub const fn provenance(&self) -> &crate::PortableProvenance {
		&self.state.provenance
	}
	pub(crate) fn set_provenance(&mut self, provenance: crate::PortableProvenance) {
		self.state.provenance = provenance;
	}
	/// Optimize executable classical SSA while retaining original structured export semantics.
	/// # Errors
	/// Rejects analysis budgets or failed independent verification.
	pub fn optimize_classical(
		mut self,
		limits: crate::classical::OptimizationLimits,
	) -> Result<(Self, crate::classical::OptimizationReport), LanguageError> {
		let before = self.state.program.snapshot();
		let old_ssa = self.state.program.retained_bytes().map_err(|error| {
			LanguageError::Diagnostic(Box::new(error.into_diagnostic(
				quest_language::Stage::Optimization,
				self.state.sources.clone(),
			)))
		})?;
		let sources = self.state.sources.clone();
		let (program, report) =
			crate::classical::optimize(self.state.program, limits).map_err(|error| {
				LanguageError::Diagnostic(Box::new(
					error.into_diagnostic(quest_language::Stage::Optimization, sources),
				))
			})?;
		self.state.retained_ir = self
			.state
			.retained_ir
			.checked_sub(old_ssa)
			.and_then(|bytes| {
				program
					.retained_bytes()
					.ok()
					.and_then(|ssa| bytes.checked_add(ssa))
			})
			.ok_or_else(|| {
				LanguageError::Diagnostic(Box::new(
					LanguageError::Budget("optimized IR accounting").into_diagnostic(
						quest_language::Stage::Optimization,
						self.state.sources.clone(),
					),
				))
			})?;
		let changed = report.constants_folded > 0
			|| report.common_expressions_removed > 0
			|| report.branches_simplified > 0
			|| report.unreachable_blocks_removed > 0
			|| report.dead_instructions_removed > 0;
		let after = program.snapshot();
		self.state.program = program;
		if changed {
			let step =
				crate::PortableScopedClaim::unchanged(crate::OptimizerSnapshot::Structured(before))
					.changed(
						crate::OptimizerSnapshot::Structured(after),
						crate::PortableClaimKind::ExactAlgebra,
					);
			let _ = self.state.provenance.advance(step, None);
		}
		Ok((self, report))
	}
	#[must_use]
	pub const fn ssa(&self) -> &ssa::VerifiedProgram {
		&self.state.program
	}
	#[must_use]
	pub fn exact_captures(&self) -> &std::collections::BTreeMap<usize, crate::Angle> {
		&self.state.exact_captures
	}
	pub(crate) fn captures(&self) -> &[ScalarValue] {
		&self.state.captures
	}
	pub(crate) fn oracle_bank(&self) -> &std::collections::BTreeMap<usize, crate::OracleFragment> {
		&self.state.oracles
	}
	/// Publish already reverified SSA and its matching bank in one transaction.
	pub(crate) fn publish_oracles(
		self,
		program: ssa::VerifiedProgram,
		oracles: std::collections::BTreeMap<usize, crate::OracleFragment>,
	) -> Result<Self, LanguageError> {
		for region in program.regions() {
			if let Some(id) = &region.oracle {
				let fragment = oracles
					.get(&id.index())
					.ok_or(LanguageError::Unsupported("missing transformed oracle"))?;
				if fragment.num_qubits() != region.parameters.len() {
					return Err(LanguageError::Unsupported("transformed oracle arity"));
				}
			}
		}
		let (mut result, ()) = self.transform_ssa(|_| Ok::<_, LanguageError>((program, ())))?;
		result.state.oracles = Arc::new(oracles);
		result.refresh_walk();
		Ok(result)
	}
	/// Compute entry register width, validate scheduling and resource budgets, and
	/// publish a strictly target-free `Program<Executable>`.
	///
	/// # Errors
	/// Rejects qubit-count overflow, storage exhaustion, or dispatch publication failures.
	pub fn compile(self) -> Result<Program<Executable>, LanguageError> {
		let sources = self.state.sources.clone();
		let (qubits, resources, schedules, dispatch) = self.plan_parts().map_err(|error| {
			LanguageError::Diagnostic(Box::new(
				error.into_diagnostic(quest_language::Stage::Preparation, sources),
			))
		})?;
		Ok(Program {
			state: Executable {
				qubits,
				verified: self,
				resources,
				schedules,
				dispatch,
			},
		})
	}

	pub(crate) fn compile_target_internal(self) -> Result<CompiledTargetParts, LanguageError> {
		Ok(self.compile_target_parts()?.0)
	}

	pub(crate) fn compile_target_parts(
		self,
	) -> Result<(CompiledTargetParts, crate::PortableProvenance), LanguageError> {
		let sources = self.state.sources.clone();
		let (qubits, resources, schedules, dispatch) = self.plan_parts().map_err(|error| {
			LanguageError::Diagnostic(Box::new(
				error.into_diagnostic(quest_language::Stage::Preparation, sources),
			))
		})?;
		let Verified {
			program: ssa,
			provenance,
			captures,
			payloads,
			oracles,
			sources,
			locations,
			..
		} = self.state;
		Ok((
			CompiledTargetParts {
				qubits,
				ssa,
				captures,
				payloads,
				oracles,
				sources,
				locations,
				resources,
				schedules,
				dispatch,
			},
			provenance,
		))
	}

	#[expect(
		clippy::too_many_lines,
		reason = "Compute entry width, account IR/sources/schedules, and prepare dispatch together"
	)]
	fn plan_parts(
		&self,
	) -> Result<
		(
			usize,
			StructuredResources,
			Vec<BlockSchedule>,
			quest_language::vm::PreparedDispatch,
		),
		LanguageError,
	> {
		let program = &self.state.program;
		let qubits = program
			.slots()
			.iter()
			.filter(|slot| slot.region == program.program().entry)
			.filter_map(|slot| match slot.ty {
				ssa::Type::Qubit(count) => Some(count),
				_ => None,
			})
			.try_fold(0usize, usize::checked_add)
			.ok_or(LanguageError::Budget("qubit count"))?;
		let limits = CompileLimits::default();
		let source_bytes = source_storage(&self.state.sources)?;
		let classical_bytes =
			self.state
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
		let extra_storage =
			self.extra_storage(&mut quest_language::quantum::RetainedStorage::default())?;
		let mut ir_bytes = self
			.state
			.retained_ir
			.checked_add(extra_storage)
			.and_then(|n| n.checked_add(std::mem::size_of_val(self.state.captures.as_ref())))
			.and_then(|n| n.checked_add(std::mem::size_of_val(self.state.locations.as_ref())))
			.ok_or(LanguageError::Budget("frontend storage"))?;
		for location in self.state.locations.iter() {
			ir_bytes = ir_bytes
				.checked_add(location.file.capacity())
				.ok_or(LanguageError::Budget("source locations"))?;
		}
		let schedule_bytes =
			self.state
				.program
				.blocks()
				.iter()
				.try_fold(0usize, |total, block| {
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
				})?;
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
			.try_reserve(self.state.program.blocks().len())
			.map_err(|_| LanguageError::Budget("schedule allocation"))?;
		for block in self.state.program.blocks() {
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
		let dispatch = quest_language::vm::prepare_dispatch(
			&self.state.program,
			&self.state.captures,
			quest_language::vm::InterpreterLimits::default(),
		)
		.map_err(|error| {
			LanguageError::Diagnostic(Box::new(language_failure(
				quest_language::Stage::Preparation,
				self.state.sources.clone(),
				quest_language::diagnostic::LanguageFailureKind::RuntimeValue,
				error.to_string(),
			)))
		})?;
		ir_bytes = ir_bytes
			.checked_add(dispatch.retained_bytes())
			.filter(|bytes| *bytes <= limits.storage_bytes)
			.ok_or(LanguageError::Budget("prepared dispatch storage"))?;
		Ok((
			qubits,
			StructuredResources {
				classical_bytes,
				ir_bytes,
				source_bytes,
			},
			schedules,
			dispatch,
		))
	}
}

impl Program<Verified> {
	#[cfg(any(feature = "workers", feature = "synthesis"))]
	pub(crate) fn retain_compilation_evidence(
		mut self,
		evidence: Vec<CompilationEvidence>,
	) -> Result<Self, LanguageError> {
		self.state.compilation_evidence.extend(evidence);
		self.refresh_evidence()?;
		Ok(self)
	}
}

#[cfg(test)]
mod optimizer_accounting_tests {
	use super::super::Constructed;
	use super::*;
	use googletest::{Result, prelude::*};

	#[gtest]
	fn repeated_shared_oracle_bank_entries_are_charged_separately() -> Result<()> {
		let mut verified = Program::<Constructed>::parse("qubit q; h q;", "bank.qasm")?.verify()?;
		let before = verified.retained_bytes()?;
		let mut builder = crate::QuantumRegionBuilder::new(1, 0)?;
		builder.gate(crate::Gate::H, &[builder.qubit(0)?], &[])?;
		let fragment = crate::OracleFragment::from_program(
			builder.finish()?.bind(&[])?,
			0.0,
			crate::MatrixPolicy::default(),
		)?;
		let body = crate::OracleFragment::shared_storage_bytes([&fragment])?;
		let mut bank = std::collections::BTreeMap::new();
		for key in 0..64 {
			bank.insert(key, fragment.clone());
		}
		verified.state.oracles = Arc::new(bank);
		let added = verified
			.retained_bytes()?
			.checked_sub(before)
			.ok_or(crate::Error::Budget("oracle bank accounting"))?;
		let entry_payload = std::mem::size_of::<(usize, crate::OracleFragment)>()
			.checked_mul(64)
			.ok_or(crate::Error::Budget("oracle bank accounting"))?;
		expect_true!(
			added
				> body
					.checked_add(entry_payload)
					.ok_or(crate::Error::Budget("oracle bank accounting"))?
		);
		Ok(())
	}
}
