//! Bound-region fusion with logical work and matrix storage estimates.
use super::{
	OptimizationReport, Rewrite, RewriteKind,
	fusion::{FusionPair, matrix_bytes},
	linear::Work,
};
use crate::{
	BoundRegion, Error, Instruction, MatrixPolicy, Operation, ProvenanceGraph, ProvenanceId, Result,
};
use std::{sync::Arc, time::Instant};

/// Weights for the portable numerical fusion heuristic.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SimulatorProfile {
	#[default]
	StateVector,
	DensityMatrix,
}

/// Logical work in a bound region before lowering gate actions to gate recipes.
///
/// Each top-level operation except a barrier counts once, including identities,
/// oracles and conditionals. Use [`crate::OptimizationTarget::forecast`] for a dispatch
/// forecast on a specific deployment.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LogicalEstimate {
	pub profile: SimulatorProfile,
	pub logical_operations: usize,
	/// One pass per logical operation for state vectors, two for density matrices.
	pub estimated_passes: usize,
	/// Work per amplitude or density entry, including the profile multiplier.
	pub arithmetic_per_element: usize,
	/// Matrix payload charged by fusion, counting shared inputs once per occurrence.
	pub matrix_bytes: usize,
	/// Largest top-level numerical operator, in qubits.
	pub maximum_matrix_qubits: usize,
	/// Top-level T and inverse T gates.
	pub t_count: usize,
	/// Depth of the whole region, including barriers.
	pub dependency_depth: usize,
}

/// Estimates for the input and output of one fusion pass under the same profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LogicalChange {
	pub before: LogicalEstimate,
	pub after: LogicalEstimate,
}

pub(super) const fn is_diagonal(operation: &Operation) -> bool {
	match operation {
		Operation::Numerical { matrix, .. } => matrix.is_diagonal(),
		Operation::Gate { gate, .. } => super::diagonal(gate.kind()),
		Operation::GlobalPhase { .. } => true,
		_ => false,
	}
}
fn operation_work(operation: &Operation) -> Result<usize> {
	if is_diagonal(operation) {
		return Ok(1);
	}
	let width = match operation {
		Operation::Gate { targets, .. } | Operation::Numerical { targets, .. } => targets.len(),
		_ => 0,
	};
	1usize
		.checked_shl(u32::try_from(width).map_err(|_| Error::Budget("cost width"))?)
		.ok_or(Error::Budget("cost width"))
}
fn score(
	work: usize,
	passes: usize,
	matrix_bytes: usize,
	profile: SimulatorProfile,
) -> Option<usize> {
	let (traffic_weight, arithmetic_weight) = match profile {
		SimulatorProfile::StateVector => (64usize, 1usize),
		SimulatorProfile::DensityMatrix => (128, 2),
	};
	passes
		.checked_mul(traffic_weight)?
		.checked_add(work.checked_mul(arithmetic_weight)?)?
		.checked_add(matrix_bytes / 1024)
}
fn profitable(
	a: &Operation,
	b: &Operation,
	dimension: usize,
	bytes: usize,
	profile: SimulatorProfile,
) -> bool {
	let Some(original) = operation_work(a)
		.ok()
		.and_then(|a| operation_work(b).ok().and_then(|b| a.checked_add(b)))
		.and_then(|work| score(work, 2, 0, profile))
	else {
		return false;
	};
	let work = if is_diagonal(a) && is_diagonal(b) {
		1
	} else {
		dimension
	};
	score(work, 1, bytes, profile).is_some_and(|candidate| candidate < original)
}

#[derive(Debug, Clone, Copy)]
pub struct FusionOptions {
	/// Maximum distinct wires in a fused operation, including external controls.
	pub max_qubits: usize,
	pub max_matrix_bytes: usize,
	pub max_fused_operations: usize,
	pub max_provenance_bytes: usize,
	/// Bounds instruction visits and history copying/appending, independently of matrix work.
	pub max_provenance_work: usize,
}
impl Default for FusionOptions {
	fn default() -> Self {
		Self {
			max_qubits: 4,
			max_matrix_bytes: 1024 * 1024,
			max_fused_operations: 32,
			max_provenance_bytes: 64 * 1024 * 1024,
			max_provenance_work: 4_000_000,
		}
	}
}

/// Compiler extension over shared semantic capabilities.
pub trait NumericalPasses: Sized {
	/// Estimate logical work and matrix storage without choosing a backend.
	/// # Errors
	/// Rejects overflow in operation widths, aggregate work or matrix storage.
	fn logical_estimate(&self, profile: SimulatorProfile) -> Result<LogicalEstimate>;
	/// # Errors
	/// Rejects invalid semantic candidates, incompatible interfaces, and configured resource limits.
	fn fuse(self, options: FusionOptions) -> Result<(Self, OptimizationReport)>;
	/// # Errors
	/// Rejects invalid semantic candidates, incompatible interfaces, and configured resource limits.
	fn fuse_with_profile(
		self,
		options: FusionOptions,
		profile: SimulatorProfile,
	) -> Result<(Self, OptimizationReport)>;
}
impl NumericalPasses for BoundRegion {
	fn logical_estimate(&self, profile: SimulatorProfile) -> Result<LogicalEstimate> {
		let mut estimate = LogicalEstimate {
			profile,
			dependency_depth: self.dependency_depth(),
			..LogicalEstimate::default()
		};
		let multiplier = match profile {
			SimulatorProfile::StateVector => 1,
			SimulatorProfile::DensityMatrix => 2,
		};
		for instruction in self.instructions() {
			let operation = &instruction.operation;
			if matches!(operation, Operation::Barrier { .. }) {
				continue;
			}
			estimate.logical_operations = estimate
				.logical_operations
				.checked_add(1)
				.ok_or(Error::Budget("logical operation count"))?;
			estimate.estimated_passes = estimate
				.estimated_passes
				.checked_add(multiplier)
				.ok_or(Error::Budget("logical pass estimate"))?;
			estimate.arithmetic_per_element = operation_work(operation)?
				.checked_mul(multiplier)
				.and_then(|work| estimate.arithmetic_per_element.checked_add(work))
				.ok_or(Error::Budget("arithmetic cost"))?;
			estimate.matrix_bytes = estimate
				.matrix_bytes
				.checked_add(matrix_bytes(operation)?)
				.ok_or(Error::Budget("program matrices"))?;
			if let Operation::Numerical { matrix, .. } = operation {
				estimate.maximum_matrix_qubits =
					estimate.maximum_matrix_qubits.max(matrix.num_qubits());
			}
			if matches!(
				operation,
				Operation::Gate {
					gate: crate::BoundGate::T | crate::BoundGate::Tdg,
					..
				}
			) {
				estimate.t_count = estimate
					.t_count
					.checked_add(1)
					.ok_or(Error::Budget("T-count"))?;
			}
		}
		Ok(estimate)
	}
	/// Fuse with the default state-vector cost profile.
	/// # Errors
	/// Rejects invalid identifiers and resource-accounting overflow.
	fn fuse(self, options: FusionOptions) -> Result<(Self, OptimizationReport)> {
		self.fuse_with_profile(options, SimulatorProfile::StateVector)
	}
	/// Fuse adjacent operations over a bounded union of ordered operands.
	/// Shared controls remain external; differing signed controls are embedded.
	/// Effects and conditionals terminate blocks. The numerical
	/// result carries all original occurrence identities as provenance.
	/// # Errors
	/// Rejects invalid retained identifiers or resource-accounting overflow; configured fusion limits skip candidates.
	#[expect(
		clippy::too_many_lines,
		reason = "Fusion admission and retained-memory accounting remain visible in one transaction"
	)]
	fn fuse_with_profile(
		mut self,
		options: FusionOptions,
		profile: SimulatorProfile,
	) -> Result<(Self, OptimizationReport)> {
		let start = Instant::now();
		let mut work = Work {
			used: 0,
			maximum: options.max_provenance_work,
		};
		work.charge(self.instructions().len())?;
		work.charge(self.provenance_arc().copy_work()?)?;
		let mut report = OptimizationReport::new(
			crate::OptimizerSnapshot::Bound(self.snapshot_id()),
			self.instructions().len(),
			self.dependency_depth(),
			Arc::clone(self.provenance_arc()),
		);
		let report_bytes = self
			.instructions()
			.len()
			.checked_mul(const { 2 * size_of::<Rewrite>() + 8 * size_of::<ProvenanceId>() })
			.ok_or(Error::Budget("fusion report storage"))?;
		let graph_limit = options
			.max_provenance_bytes
			.checked_sub(report_bytes)
			.ok_or(Error::Budget("fusion provenance storage"))?
			.min(self.limits().max_provenance_bytes);
		let mut provenance = ProvenanceGraph::edit(Arc::clone(self.provenance_arc()), graph_limit)?;
		let mut representatives = self
			.instructions()
			.iter()
			.map(|item| (item.id, item.id))
			.collect::<std::collections::BTreeMap<_, _>>();
		let before = self.logical_estimate(profile)?;
		let policy = MatrixPolicy {
			max_bytes: options.max_matrix_bytes.min(self.limits().max_matrix_bytes),
		};
		// The source owns every input matrix until replace_compiled. Only an
		// intermediate product can be released while extending the current block.
		let mut resident_bytes = before.matrix_bytes;
		report.peak_matrix_bytes = resident_bytes;
		let mut output: Vec<Instruction> = vec![];
		let mut block_len = 0usize;
		for instruction in self.instructions().iter().cloned() {
			if block_len < options.max_fused_operations
				&& let Some(previous) = output.last()
				&& let Some(pair) = FusionPair::new(
					&previous.operation,
					&instruction.operation,
					options.max_qubits,
				)
				&& let Some(storage) =
					pair.storage(policy, resident_bytes, self.limits().max_matrix_bytes)
				&& profitable(
					&previous.operation,
					&instruction.operation,
					pair.dimension(),
					storage.result,
					profile,
				) {
				report.peak_matrix_bytes = report.peak_matrix_bytes.max(storage.peak);
				// Numeric overflow does not invalidate the unfused input.
				let operation = match pair.compose(policy) {
					Ok(operation) => operation,
					Err(Error::NonFinite | Error::Budget(_)) => {
						output.push(instruction);
						block_len = 1;
						continue;
					}
					Err(error) => return Err(error),
				};
				let released = if block_len > 1 {
					matrix_bytes(&previous.operation)?
				} else {
					0
				};
				resident_bytes = storage.retain(resident_bytes, released)?;
				let previous = output.pop().ok_or(Error::InvalidId)?;
				let inputs = vec![previous.provenance, instruction.provenance];
				work.charge(inputs.len())?;
				let history = provenance.rewrite(&inputs, graph_limit)?;
				representatives.insert(instruction.id, previous.id);
				report.rewrites.push(Rewrite {
					kind: RewriteKind::NumericalFusion,
					inputs,
					provenance: history,
					output: Some(previous.id),
				});
				output.push(Instruction {
					id: previous.id,
					provenance: history,
					source: previous.source,
					angle_targets: Arc::from([]),
					operation,
				});
				block_len = block_len
					.checked_add(1)
					.ok_or(Error::Budget("fusion block length"))?;
				continue;
			}
			output.push(instruction);
			block_len = 1;
		}
		report.work = work.used;
		if report.rewrites.is_empty() {
			report.matrix_bytes = before.matrix_bytes;
			report.logical = Some(LogicalChange {
				before,
				after: before,
			});
			report.elapsed = start.elapsed();
			return Ok((self, report));
		}
		// Fusion always retains the first ID in each adjacent block. Resolve
		// only this pass's occurrence mapping, not historical source identities.
		report.provenance = Arc::new(provenance);

		let dependencies = self
			.dependencies()
			.iter()
			.map(|edge| {
				let before = *representatives.get(&edge.before).ok_or(Error::InvalidId)?;
				let after = *representatives.get(&edge.after).ok_or(Error::InvalidId)?;
				Ok(crate::DependencyEdge {
					before,
					after,
					kind: edge.kind,
				})
			})
			.collect::<Result<Vec<_>>>()?
			.into_iter()
			.filter(|edge| edge.before != edge.after)
			.collect();
		report.after_operations = output.len();
		self = self.replace_compiled(output, dependencies, Arc::clone(&report.provenance))?;
		report.claim = report.claim.changed(
			crate::OptimizerSnapshot::Bound(self.snapshot_id()),
			crate::PassClaim::NumericalRounding,
		);
		let after = self.logical_estimate(profile)?;
		report.matrix_bytes = after.matrix_bytes;
		report.logical = Some(LogicalChange { before, after });
		report.after_depth = after.dependency_depth;
		report.elapsed = start.elapsed();
		Ok((self, report))
	}
}
