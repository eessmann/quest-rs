//! Bound-region fusion with logical work and matrix storage estimates.
use super::{
	OptimizationReport, Rewrite, RewriteKind,
	fusion::{FusionStatus, FusionUsage, Order, Prepared, matrix_bytes},
};
use crate::{BoundRegion, Error, FusedRegion, Instruction, Operation, Result, VerifiedFusionOrder};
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
	/// Logical matrix payload, counting shared inputs once per occurrence.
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
	/// All new products and temporary matrices live at once in this order.
	pub max_matrix_bytes: usize,
	/// Cumulative 16 × dimension³ units per attempted product, even on failure.
	pub max_matrix_work: usize,
	pub max_fused_operations: usize,
	/// Space for the edited graph, reports, witness and verifier scratch.
	pub max_provenance_bytes: usize,
	/// Preparation, verification, scoring and history work, independent of products.
	pub max_provenance_work: usize,
}
impl Default for FusionOptions {
	fn default() -> Self {
		Self {
			max_qubits: 4,
			max_matrix_bytes: 1024 * 1024,
			max_matrix_work: 10_000_000,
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
	fn fuse(self, options: FusionOptions) -> Result<(FusedRegion, OptimizationReport)>;
	/// # Errors
	/// Rejects invalid semantic candidates, incompatible interfaces, and configured resource limits.
	fn fuse_with_profile(
		self,
		options: FusionOptions,
		profile: SimulatorProfile,
	) -> Result<(FusedRegion, OptimizationReport)>;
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
	fn fuse(self, options: FusionOptions) -> Result<(FusedRegion, OptimizationReport)> {
		self.fuse_with_profile(options, SimulatorProfile::StateVector)
	}
	/// Fuse adjacent operations over a bounded union of ordered operands.
	/// Shared controls remain external; differing signed controls are embedded.
	/// Effects and conditionals terminate blocks. The numerical
	/// result carries all original occurrence identities as provenance and is
	/// strictly terminal (`FusedRegion`).
	/// # Errors
	/// Rejects invalid inputs, resource-accounting overflow or an insufficient
	/// allowance for the initial report, history and ordering witness. Optional
	/// exhaustion preserves prior rewrites in the verified result.
	fn fuse_with_profile(
		self,
		options: FusionOptions,
		profile: SimulatorProfile,
	) -> Result<(FusedRegion, OptimizationReport)> {
		let start = Instant::now();
		let mut prepared = Prepared::new(
			&self,
			options.max_provenance_work,
			options.max_provenance_bytes,
			None,
		)?;
		let before = self.logical_estimate(profile)?;
		let mut report = OptimizationReport::new(
			crate::OptimizerSnapshot::Bound(self.snapshot_id()),
			self.instructions().len(),
			before.dependency_depth,
			Arc::clone(self.provenance_arc()),
		);
		let mut usage = FusionUsage {
			work: prepared.work,
			..FusionUsage::default()
		};
		let mut order = Order::new(
			&self,
			options.max_matrix_bytes,
			options.max_matrix_work,
			options.max_provenance_work,
			&mut usage,
			None,
		)?;
		let mut output: Vec<Instruction> = vec![];
		let mut block_len = 0usize;
		for instruction in self.instructions().iter().cloned() {
			if block_len < options.max_fused_operations
				&& let Some(previous) = output.last_mut()
				&& let Some(proposal) = order.propose(
					previous,
					&instruction,
					options.max_qubits,
					|dimension, bytes| {
						profitable(
							previous.operation(),
							instruction.operation(),
							dimension,
							bytes,
							profile,
						)
					},
				)?
				&& let Some(inputs) = proposal.commit(previous, &mut prepared, Some(previous.id))?
			{
				report.rewrites.push(Rewrite {
					kind: RewriteKind::NumericalFusion,
					inputs: inputs.into(),
					provenance: previous.provenance,
					output: Some(previous.id),
				});
				block_len = block_len
					.checked_add(1)
					.ok_or(Error::Budget("fusion block length"))?;
				continue;
			}
			output.push(instruction);
			block_len = 1;
		}
		report.work = usage.work;
		report.matrix_work = usage.matrix_work;
		report.peak_matrix_bytes = usage.peak;
		report.fusion_status = Some(usage.status);
		let fused = if report.rewrites.is_empty() {
			let identity = VerifiedFusionOrder::identity(&self)?;
			self.into_fused(identity)?
		} else {
			let order: Vec<_> = self.instructions().iter().map(Instruction::id).collect();
			let dependencies =
				prepared
					.trace
					.verify(&self, order.iter().copied(), &output, &prepared.history)?;
			let history = Arc::new(prepared.history);
			let verified = VerifiedFusionOrder::verify(
				&self,
				&order,
				output,
				dependencies,
				Arc::clone(&history),
			);
			match verified.and_then(|order| self.clone().into_fused(order)) {
				Ok(program) => {
					report.provenance = history;
					program
				}
				Err(
					Error::Budget("compiled region storage" | "fused region storage")
					| Error::StorageLimit,
				) => {
					report.rewrites.clear();
					report.fusion_status = Some(FusionStatus::ProgramBytes);
					let identity = VerifiedFusionOrder::identity(&self)?;
					self.into_fused(identity)?
				}
				Err(error) => return Err(error),
			}
		};
		report.finish_fusion(fused, before, start)
	}
}

impl OptimizationReport {
	fn finish_fusion(
		mut self,
		program: FusedRegion,
		before: LogicalEstimate,
		start: Instant,
	) -> Result<(FusedRegion, Self)> {
		let after = if self.rewrites.is_empty() {
			before
		} else {
			self.claim = self.claim.changed(
				crate::OptimizerSnapshot::Fused(program.snapshot_id()),
				crate::PassClaim::NumericalRounding,
			);
			logical_estimate_from_fused(&program, before.profile)?
		};
		self.after_operations = program.instructions().len();
		self.matrix_bytes = program.matrix_bytes();
		self.logical = Some(LogicalChange { before, after });
		self.after_depth = after.dependency_depth;
		self.elapsed = start.elapsed();
		Ok((program, self))
	}
}

fn logical_estimate_from_fused(
	fused: &FusedRegion,
	profile: SimulatorProfile,
) -> Result<LogicalEstimate> {
	let mut estimate = LogicalEstimate {
		profile,
		dependency_depth: fused.dependency_depth(),
		..LogicalEstimate::default()
	};
	let multiplier = match profile {
		SimulatorProfile::StateVector => 1,
		SimulatorProfile::DensityMatrix => 2,
	};
	for instruction in fused.instructions() {
		let operation = instruction.operation();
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
