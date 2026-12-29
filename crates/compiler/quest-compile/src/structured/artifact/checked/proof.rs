//! Verify the original certificates separately from their links to the graph.
use super::super::{CompilationEvidence, FiniteSourceEvidence, evidence::replay};
use super::{ArtifactError, ArtifactLimits, Budget, Result, invalid};
use crate::EvidenceLocation;

impl FiniteSourceEvidence {
	pub(super) fn admit(&self, budget: &mut Budget) -> Result<()> {
		// The caller has admitted the report and its index storage. Charge the
		// sparse walk once, then each actual traversal to a certified ancestor.
		let limits = budget.0;
		budget.work(self.history.len())?;
		budget.work(self.occurrences.len())?;
		budget.work(self.bindings.len())?;
		budget.work(self.certificates.len())?;
		for node in &self.history {
			budget.work(node.inputs.len())?;
		}
		for item in &self.occurrences {
			budget.work(item.targets.len())?;
		}
		for record in &self.certificates {
			budget.finite_site(record)?;
		}

		budget.0.nodes = self.validate(limits, budget.0.nodes)?;
		for record in &self.certificates {
			budget.replay(record)?;
		}
		Ok(())
	}
}

impl Budget {
	/// Retained imports are anchored in the original edition, including
	/// those with a deleted schedule or no surviving call after an edit.
	pub(super) fn imported(&mut self, source: &super::Invocation) -> Result<()> {
		self.work(source.original().verified().program().routines.len())?;
		for (_, records) in source.original().finite_certificates() {
			self.work(records.len())?;
			for record in records {
				self.finite_site(record)?;
				self.replay(record)?;
			}
		}
		Ok(())
	}

	fn finite_site(&mut self, record: &CompilationEvidence) -> Result<()> {
		let EvidenceLocation::Finite {
			targets,
			controls,
			outputs,
			..
		} = &record.location
		else {
			return Err(invalid("expected finite certificate"));
		};
		self.work(targets.len())?;
		self.work(controls.len())?;
		self.work(outputs.len())?;
		check_width(record, targets.len().saturating_add(controls.len()))?;
		Ok(())
	}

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
		let (proof, policy) = replay(
			record,
			ArtifactLimits {
				compile,
				bytes,
				matrix_bytes: 0,
			},
		)
		.map_err(proof_error)?;
		if let EvidenceLocation::Finite { controls, .. } = &record.location {
			let width = controls.len().saturating_add(1);
			check_width(record, width)?;
			let controls = controls
				.iter()
				.enumerate()
				.map(|(index, c)| quest_math::Control {
					qubit: index.saturating_add(1),
					positive: c.state == crate::ControlState::One,
				})
				.collect::<Vec<_>>();
			quest_math::lift_controlled_rotation(&proof, width, 0, &controls, policy)
				.map_err(proof_error)?;
		}
		Ok(())
	}

	pub(super) fn structured(&mut self, record: &CompilationEvidence) -> Result<()> {
		let crate::EvidenceLocation::Structured {
			block,
			interface,
			outputs,
			..
		} = &record.location
		else {
			return Err(invalid("finite certificate without finite history"));
		};
		self.work(interface.len().saturating_add(outputs.len()))?;
		let owner = block.owner();
		check_width(record, interface.len())?;
		if !(1..u64::MAX).contains(&owner.value()) {
			return Err(invalid("invalid structured certificate site"));
		}
		// The original site may have been deleted. All outgoing linear values
		// and ordered wires still belong to the same historical program.
		let mut wires = std::collections::BTreeSet::new();
		for &(slot, wire) in interface {
			if slot.owner() != owner || !wires.insert((slot, wire)) {
				return Err(invalid("invalid structured certificate wires"));
			}
		}
		let mut linear = std::collections::BTreeSet::new();
		for &id in outputs {
			if id.owner() != owner || !linear.insert(id) {
				return Err(invalid("invalid structured certificate outputs"));
			}
		}
		self.replay(record)?;
		// Each one-wire operation, including its inherited controls,
		// leaves one linear value per interface wire. A scalar omega
		// occupies six one-wire gates. A deletion leaves no values.
		let gates = record
			.candidate
			.operations
			.iter()
			.try_fold(0usize, |n, op| {
				n.checked_add(if op.gate == quest_math::Gate::W { 6 } else { 1 })
					.ok_or(ArtifactError::Budget)
			})?;
		if gates.checked_mul(interface.len()) != Some(outputs.len()) {
			return Err(invalid("unexpected structured certificate output count"));
		}
		Ok(())
	}
}

fn check_width(record: &CompilationEvidence, width: usize) -> Result<()> {
	if width == 0 || width > record.limits.qubits.min(4) {
		return Err(invalid("certificate exceeds its recorded lift width"));
	}
	Ok(())
}

fn proof_error(error: quest_math::Error) -> ArtifactError {
	match error {
		quest_math::Error::Budget { .. } | quest_math::Error::Resource(_) => ArtifactError::Budget,
		error => invalid(error),
	}
}
