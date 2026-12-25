//! Reconstruct only the selected pre-terminal lineage and its final treatment.
use super::{BeamReport, Candidate, Error, OptimizerSnapshot, PassClaim, Result, ScopedClaim};

impl BeamReport {
	pub(super) fn select(
		&mut self,
		steps: impl IntoIterator<Item = ScopedClaim>,
		output: OptimizerSnapshot,
	) -> Result<()> {
		for step in steps {
			self.claim = self.claim.then(step)?;
			if step.kind() != PassClaim::Unchanged {
				if self.selected_steps.len() >= super::MAX_STEPS {
					return Err(Error::InvalidId);
				}
				self.selected_steps.push(step);
			}
		}
		if self.claim.output() != output {
			return Err(Error::InvalidId);
		}
		Ok(())
	}

	pub(super) fn select_candidate(&mut self, pool: &[Candidate], best: usize) -> Result<()> {
		let selected = pool.get(best).ok_or(Error::InvalidId)?;
		self.select_ancestors(pool, best)?;
		self.fusion = selected.scored.fusion;
		let output = selected
			.scored
			.terminal
			.as_ref()
			.map_or_else(
				|| OptimizerSnapshot::Bound(selected.bound.snapshot_id()),
				|fused| OptimizerSnapshot::Fused(fused.snapshot_id()),
			);
		self.select([selected.scored.claim], output)
	}

	// Each generator extends a previous round. The hard beam round limit
	// bounds the stack and the number of retained executable transitions.
	fn select_ancestors(&mut self, pool: &[Candidate], index: usize) -> Result<()> {
		let child = pool.get(index).ok_or(Error::InvalidId)?;
		if let Some((parent, kind)) = child.parent {
			if parent >= index {
				return Err(Error::InvalidId);
			}
			self.select_ancestors(pool, parent)?;
			let input = &pool.get(parent).ok_or(Error::InvalidId)?.bound;
			let output = OptimizerSnapshot::Bound(child.bound.snapshot_id());
			let step = ScopedClaim::unchanged(OptimizerSnapshot::Bound(input.snapshot_id()))
				.changed(output, kind);
			self.select([step], output)?;
		}
		Ok(())
	}

	#[cfg(feature = "workers")]
	pub(super) fn retain_histories(
		&mut self,
		exact: Option<std::sync::Arc<super::ExactHistory>>,
		approx: Option<std::sync::Arc<super::ApproxHistory>>,
		cumulative_error: Option<crate::RBig>,
	) {
		self.retained_exact_history = exact;
		let mut current = self.retained_exact_history.as_ref();
		while let Some(history) = current {
			self.exact_regions
				.push(std::sync::Arc::clone(&history.certificate));
			current = history.parent.as_ref();
		}
		self.exact_regions.reverse();
		self.retained_approx_history = approx;
		let mut current = self.retained_approx_history.as_ref();
		while let Some(history) = current {
			match &history.certificate {
				super::ApproxEvidence::Synthesis(certificate) => {
					self.local_rotations
						.push(std::sync::Arc::clone(certificate));
				}
				super::ApproxEvidence::Mitm(certificate) => {
					self.approx_regions.push(std::sync::Arc::clone(certificate));
				}
			}
			current = history.parent.as_ref();
		}
		self.local_rotations.reverse();
		self.approx_regions.reverse();
		self.cumulative_error = cumulative_error;
	}
}

/// Global mode admits only composable unitary requests. Every replacement
/// has already passed parent certification and its source effect check.
#[cfg(feature = "workers")]
pub(super) fn certified_kind(
	config: &crate::TargetOptions,
	spent: &crate::RBig,
) -> Result<PassClaim> {
	match config.approximation() {
		crate::ApproximationMode::Global(limit) if spent <= limit.value() => {
			Ok(PassClaim::GlobalCertified)
		}
		crate::ApproximationMode::Local(limit) if spent <= limit.value() => {
			Ok(PassClaim::LocalCertified)
		}
		_ => Err(Error::Budget("beam cumulative approximation allowance")),
	}
}

/// Parent-checked evidence for one selected change before any later passes.
#[cfg(feature = "workers")]
#[derive(Debug, Clone, Copy)]
pub enum BeamCertificate<'a> {
	Exact(&'a crate::ExactRegionCertificate),
	Rotation(&'a crate::RotationCertificate),
	Approximate(&'a crate::ApproxRegionCertificate),
}

#[cfg(feature = "workers")]
impl BeamReport {
	/// Look up the proposal certified for this executable transition.
	/// A subsequent rewrite or numerical product has its own output identity.
	#[must_use]
	pub fn certificate_for(&self, step: &ScopedClaim) -> Option<BeamCertificate<'_>> {
		if !self.selected_steps.contains(step) {
			return None;
		}
		let OptimizerSnapshot::Bound(output) = step.output() else {
			return None;
		};
		let mut exact = self.retained_exact_history.as_deref();
		while let Some(history) = exact {
			if history.output == output {
				return Some(BeamCertificate::Exact(&history.certificate));
			}
			exact = history.parent.as_deref();
		}
		let mut approx = self.retained_approx_history.as_deref();
		while let Some(history) = approx {
			if history.output == output {
				return Some(match &history.certificate {
					super::ApproxEvidence::Synthesis(rotation) => {
						BeamCertificate::Rotation(rotation)
					}
					super::ApproxEvidence::Mitm(region) => BeamCertificate::Approximate(region),
				});
			}
			approx = history.parent.as_deref();
		}
		None
	}
}
