//! Verified SSA stage, classical optimization hooks, and lowering entry point.
use super::{
	CompilationEvidence, FiniteSourceEvidence, InputSpecialization, Lowered, MacroLocation,
	Program, ScalarValue, SourceMap, ssa, storage, syntax,
};
use crate::LanguageError;
use std::sync::Arc;

/// SSA has independent ownership, dominance, signature and effect verification.
#[derive(Debug, Clone)]
pub struct Verified {
	pub(super) walk: storage::StorageWalk,
	pub(super) program: ssa::VerifiedProgram,
	pub(super) origin_snapshot: ssa::SnapshotId,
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
	/// Optimize executable classical SSA while retaining original structured export semantics.
	/// # Errors
	/// Rejects analysis budgets or failed independent verification.
	pub fn optimize_classical(
		mut self,
		limits: crate::classical::OptimizationLimits,
	) -> Result<(Self, crate::classical::OptimizationReport), LanguageError> {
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
		self.state.program = program;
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
	/// Compute the register width from the verified entry region.
	///
	/// # Errors
	/// Rejects overflow of the total qubit count.
	pub fn lower(self) -> Result<Program<Lowered>, LanguageError> {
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
			.ok_or_else(|| {
				LanguageError::Diagnostic(Box::new(
					LanguageError::Budget("qubit count").into_diagnostic(
						quest_language::Stage::Lowering,
						self.state.sources.clone(),
					),
				))
			})?;
		Ok(Program {
			state: Lowered {
				verified: self,
				qubits,
			},
		})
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
