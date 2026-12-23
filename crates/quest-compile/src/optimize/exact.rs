//! Phase-preserving rewrites before binding.
use super::{OptimizationReport, Rewrite, RewriteKind, linear::Work};
use crate::{Error, Gate, ProvenanceGraph, ProvenanceId, QuantumRegion, Result};
use quest_language::quantum::model::{Occurrence, SemanticOperation};
use std::{sync::Arc, time::Instant};

fn semantic_matrix_bytes(occurrences: &[Occurrence]) -> Result<usize> {
	occurrences.iter().try_fold(0usize, |sum, o| {
		let bytes = match &o.operation {
			SemanticOperation::Numerical { matrix, .. } => matrix.bytes(),
			SemanticOperation::Channel { kraus, .. } => {
				kraus.iter().try_fold(0usize, |sum, k| {
					sum.checked_add(k.bytes())
						.ok_or(Error::Budget("program matrices"))
				})?
			}
			_ => 0,
		};
		sum.checked_add(bytes)
			.ok_or(Error::Budget("program matrices"))
	})
}

fn identity(op: &SemanticOperation) -> bool {
	match op {
		SemanticOperation::Gate { gate: Gate::Id, .. } => true,
		SemanticOperation::Gate {
			gate: Gate::Rx(a) | Gate::Ry(a) | Gate::Rz(a) | Gate::Phase(a),
			..
		} => a.is_zero(),
		SemanticOperation::GlobalPhase { angle, .. } => angle.is_zero(),
		_ => false,
	}
}

fn combine(
	a: &SemanticOperation,
	b: &SemanticOperation,
) -> Option<(RewriteKind, Option<SemanticOperation>)> {
	match (a, b) {
		(
			SemanticOperation::Gate {
				gate: x,
				targets: tx,
				controls: cx,
			},
			SemanticOperation::Gate {
				gate: y,
				targets: ty,
				controls: cy,
			},
		) if tx == ty && cx == cy => {
			if x.angles().all(crate::Angle::safe_inverse)
				&& y.angles().all(crate::Angle::safe_inverse)
				&& x.adjoint()
					.ok()
					.and_then(|adjoint| adjoint.equivalent_checked(y).ok())
					== Some(true)
			{
				return Some((RewriteKind::InverseCancellation, None));
			}
			let gate = match (x, y) {
				(Gate::Rx(a), Gate::Rx(b)) => Gate::Rx(a.plus_exact(b)?),
				(Gate::Ry(a), Gate::Ry(b)) => Gate::Ry(a.plus_exact(b)?),
				(Gate::Rz(a), Gate::Rz(b)) => Gate::Rz(a.plus_exact(b)?),
				(Gate::Phase(a), Gate::Phase(b)) => Gate::Phase(a.plus_exact(b)?),
				_ => return None,
			};
			let op = SemanticOperation::Gate {
				gate,
				targets: tx.clone(),
				controls: cx.clone(),
			};
			Some((
				RewriteKind::ExactAngleMerge,
				if identity(&op) { None } else { Some(op) },
			))
		}
		(
			SemanticOperation::GlobalPhase {
				angle: a,
				controls: ca,
			},
			SemanticOperation::GlobalPhase {
				angle: b,
				controls: cb,
			},
		) if ca == cb => {
			let angle = a.plus_exact(b)?;
			Some((
				RewriteKind::ExactAngleMerge,
				if angle.is_zero() {
					None
				} else {
					Some(SemanticOperation::GlobalPhase {
						angle,
						controls: ca.clone(),
					})
				},
			))
		}
		_ => None,
	}
}

fn commutes(a: &SemanticOperation, b: &SemanticOperation) -> bool {
	if !matches!(
		a,
		SemanticOperation::Gate { .. } | SemanticOperation::GlobalPhase { .. }
	) || !matches!(
		b,
		SemanticOperation::Gate { .. } | SemanticOperation::GlobalPhase { .. }
	) {
		return false;
	}
	if diagonal(a) && diagonal(b) {
		return true;
	}
	!a.qubits().any(|wire| b.qubits().any(|other| other == wire))
}
const fn diagonal(operation: &SemanticOperation) -> bool {
	match operation {
		SemanticOperation::Gate { gate, .. } => super::diagonal(gate.kind()),
		SemanticOperation::GlobalPhase { .. } => true,
		_ => false,
	}
}
fn commuting_candidate(
	output: &[Occurrence],
	operation: &SemanticOperation,
	work: &mut Work,
) -> Result<Option<(usize, RewriteKind, Option<SemanticOperation>)>> {
	// Bounded search prevents quadratic work on very large independent circuits.
	for (index, previous) in output.iter().enumerate().rev().take(128) {
		work.charge(1)?;
		// Candidate proof may perform one newly rounded exact-angle conversion.
		// Charge it before the proof; prior constant evidence is shared.
		work.charge(1)?;
		if let Some((kind, combined)) = combine(&previous.operation, operation) {
			return Ok(Some((index, kind, combined)));
		}
		if !commutes(&previous.operation, operation) {
			break;
		}
	}
	Ok(None)
}

/// Bounded exact rewrites. Storage covers retained history and report forecasts;
/// source matrix payloads and allocator metadata are excluded.
#[derive(Debug, Clone, Copy)]
pub struct ExactOptions {
	pub max_work: usize,
	pub max_bytes: usize,
}
impl Default for ExactOptions {
	fn default() -> Self {
		Self {
			max_work: 4_000_000,
			max_bytes: 64 * 1024 * 1024,
		}
	}
}

/// Compiler extension over shared semantic capabilities.
pub trait ExactPasses: Sized {
	/// # Errors
	/// Rejects invalid semantic candidates, incompatible interfaces, and configured resource limits.
	fn optimize_exact(self) -> Result<(Self, OptimizationReport)>;
	/// # Errors
	/// Rejects invalid semantic candidates, incompatible interfaces, and configured resource limits.
	fn optimize_exact_with_options(
		self,
		options: ExactOptions,
	) -> Result<(Self, OptimizationReport)>;
}
impl ExactPasses for QuantumRegion {
	/// Guarded exact algebra with a bounded dependency search. Disjoint symbolic
	/// unitaries and diagonal gates may commute. Effects, barriers and unknown
	/// matrix payloads stop the search. Explicit user order constraints
	/// conservatively disable these rewrites. Successful finite bindings stay
	/// valid; source conversion obligations prevent unsafe cancellation.
	/// # Errors
	/// Rejects invalid identifiers or cyclic dependencies when rebuilding the optimized program.
	fn optimize_exact(self) -> Result<(Self, OptimizationReport)> {
		self.optimize_exact_with_options(ExactOptions::default())
	}
	/// Apply exact rewrites within explicit work and provenance/report storage bounds.
	/// # Errors
	/// Rejects exhausted budgets or invalid rebuilt dependencies, without publishing partial edits.
	fn optimize_exact_with_options(
		self,
		options: ExactOptions,
	) -> Result<(Self, OptimizationReport)> {
		let mut work = Work {
			used: 0,
			maximum: options.max_work,
		};
		work.charge(self.occurrences().len())?;
		work.charge(self.provenance_arc().copy_work()?)?;
		let report_bytes = self
			.occurrences()
			.len()
			.checked_mul(const { 2 * size_of::<Rewrite>() + 8 * size_of::<ProvenanceId>() })
			.ok_or(Error::Budget("exact report storage"))?;
		let graph_limit = options
			.max_bytes
			.checked_sub(report_bytes)
			.ok_or(Error::Budget("exact report storage"))?
			.min(self.limits().max_provenance_bytes);
		let start = Instant::now();
		let mut report = OptimizationReport::new(
			crate::OptimizerSnapshot::Region(self.snapshot_id()),
			self.occurrences().len(),
			self.dependency_depth(),
			Arc::clone(self.provenance_arc()),
		);
		let mut provenance = ProvenanceGraph::edit(Arc::clone(self.provenance_arc()), graph_limit)?;
		report.matrix_bytes = semantic_matrix_bytes(self.occurrences())?;
		report.peak_matrix_bytes = report.matrix_bytes;
		if !self.explicit_edges().is_empty() {
			report.elapsed = start.elapsed();
			report.work = work.used;
			return Ok((self, report));
		}
		let mut output: Vec<Occurrence> = vec![];
		for mut op in self.occurrences().iter().cloned() {
			if identity(&op.operation) {
				work.charge(1)?;
				let history = provenance.rewrite(&[op.provenance], graph_limit)?;
				report.removed.push(op.provenance);
				report.rewrites.push(Rewrite {
					kind: RewriteKind::Identity,
					inputs: vec![op.provenance],
					provenance: history,
					output: None,
				});
				continue;
			}
			if let Some((index, kind, combined)) =
				commuting_candidate(&output, &op.operation, &mut work)?
			{
				// The index comes from this unchanged output slice.
				work.charge(output.len().saturating_sub(index))?;
				let previous = output.remove(index);
				let inputs = vec![previous.provenance, op.provenance];
				work.charge(inputs.len())?;
				let history = provenance.rewrite(&inputs, graph_limit)?;
				let output_id = combined.as_ref().map(|_| previous.id);
				report.rewrites.push(Rewrite {
					kind,
					inputs: inputs.clone(),
					provenance: history,
					output: output_id,
				});
				if let Some(operation) = combined {
					op = Occurrence {
						id: previous.id,
						provenance: history,
						source: previous.source,
						operation,
					};
				} else {
					report.removed.extend(inputs);
					continue;
				}
			}
			output.push(op);
		}
		report.after_operations = output.len();
		report.elapsed = start.elapsed();
		report.work = work.used;
		if report.rewrites.is_empty() {
			return Ok((self, report));
		}
		report.provenance = Arc::new(provenance);
		let (p, claim) = crate::optimize::publish_region(
			&self,
			output,
			&report.provenance,
			crate::PassClaim::ExactAlgebra,
		)?;
		report.claim = claim;
		report.after_depth = p.dependency_depth();
		report.elapsed = start.elapsed();
		Ok((p, report))
	}
}
