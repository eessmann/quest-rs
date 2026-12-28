//! Verify the original certificates separately from their links to the graph.
use super::super::{CompilationEvidence, FiniteSourceEvidence, evidence::replay};
use super::{ArtifactError, ArtifactLimits, Budget, Result, invalid};

impl FiniteSourceEvidence {
	pub(super) fn admit(&self, budget: &mut Budget) -> Result<()> {
		// The caller has admitted the report and its index storage. Charge the
		// sparse walk once, then each actual traversal to a certified ancestor.
		let graph = self.history.iter().fold(self.history.len(), |n, node| {
			n.saturating_add(node.inputs.len())
		});
		let sites = self.occurrences.len().saturating_add(self.bindings.len());
		let limits = budget.0;
		budget.work(graph.saturating_add(sites))?;
		budget.0.nodes = self.validate(limits, budget.0.nodes)?;
		for record in &self.certificates {
			budget.replay(record)?;
		}
		Ok(())
	}
}

impl Budget {
	pub(super) fn replay(&mut self, record: &CompilationEvidence) -> Result<()> {
		let epsilon = f64::from_bits(record.epsilon_bits);
		if !(epsilon > 0.0 && epsilon < 1.0) {
			return Err(invalid("rotation tolerance outside (0, 1)"));
		}
		// A deleted rotation still consumes a proof visit. The bounded precision
		// and Taylor policies cap each one-qubit comparison independently.
		let compile = self.0;
		self.work(record.candidate.operations.len().saturating_add(1))?;
		// The returned proof owns its target and sequence while the verifier's
		// local scratch is still live. Leave room for its squared rational bound.
		let retained = record.retained_bytes().saturating_add(2 * 16_384);
		let bytes = compile
			.storage_bytes
			.checked_sub(retained)
			.ok_or(ArtifactError::Budget)?;
		replay(
			record,
			ArtifactLimits {
				compile,
				bytes,
				matrix_bytes: 0,
			},
		)
		.map_err(|error| match error {
			quest_math::Error::Resource(_) | quest_math::Error::Budget { .. } => {
				ArtifactError::Budget
			}
			error => invalid(error),
		})
	}
}
