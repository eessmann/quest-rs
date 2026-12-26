//! Shared structured worker errors, reports, and SSA window lowering helpers.
use super::super::exact::{self, ResolvedGate, Wire};
use super::super::{ScalarValue, StructuredOccurrence};
use crate::{LanguageError, RBig};
use quest_language::{
	GateKind as G, SourceSpan,
	ssa::{self, InstructionKind as K, ValueId},
};
use quest_math::{ExactCertificate, Gate as M, Limits, Operation, Sequence};
use std::collections::BTreeMap;

type Result<T> = std::result::Result<T, StructuredWorkerError>;

#[derive(Debug, thiserror::Error)]
pub enum StructuredWorkerError {
	#[error(transparent)]
	Candidate(#[from] crate::WorkerError),
	#[error(transparent)]
	Generator(#[from] crate::GenerationError),
	#[error(transparent)]
	Language(#[from] LanguageError),
	#[error(transparent)]
	Circuit(#[from] crate::Error),
	#[error(transparent)]
	Quantum(#[from] crate::StructuredQuantumError),
	#[cfg(feature = "workers")]
	#[error(transparent)]
	Worker(#[from] crate::optimizer::Error),
	#[error(transparent)]
	Mathematics(#[from] quest_math::Error),
	#[error(
		"explicit synthesis requires a bound rotation and a static, nonaliased interface at {0:?}"
	)]
	Unbound(StructuredOccurrence),
	#[cfg(test)]
	#[error(
		"explicit synthesis requires a bound rotation and a static, nonaliased interface at {0:?}"
	)]
	UnboundLinear(crate::structured::edit::Occurrence),
}
#[derive(Debug, Clone)]
pub struct StructuredRotationCertificate {
	pub occurrence: StructuredOccurrence,
	/// Target first, followed by signed controls in caller order.
	pub interface: Vec<ssa::Place>,
	pub seed: u64,
	pub certificate: quest_math::ControlledApproxCertificate,
	pub outputs: Vec<ValueId>,
}
#[derive(Debug, Clone)]
pub struct StructuredSynthesisReport {
	pub(super) claim: crate::ScopedClaim,
	pub rotations: Vec<StructuredRotationCertificate>,
	/// An exact classical trace count, or maximum-path count through an acyclic CFG.
	/// A trace must complete without inputs or quantum observations within fixed budgets.
	/// Unproved cycles or observations retain local certificates without a global claim.
	pub(super) operator_error_bound: Option<RBig>,
}
impl StructuredSynthesisReport {
	/// Whole-program error only when all effects admit composition.
	#[must_use]
	pub const fn operator_error_bound(&self) -> Option<&RBig> {
		self.operator_error_bound.as_ref()
	}

	#[must_use]
	pub const fn claim(&self) -> &crate::ScopedClaim {
		&self.claim
	}
}

#[derive(Debug, Clone)]
pub struct StructuredExactCertificate {
	pub occurrences: Vec<StructuredOccurrence>,
	pub interface: Vec<ssa::Place>,
	pub seed: u64,
	pub certificate: ExactCertificate,
	pub outputs: Vec<ValueId>,
}
#[derive(Debug, Clone)]
pub struct StructuredSkippedCandidate {
	pub occurrences: Vec<StructuredOccurrence>,
	pub reason: String,
}
#[derive(Debug, Clone)]
pub struct StructuredZxReport {
	pub(super) claim: crate::ScopedClaim,
	pub accepted: Vec<StructuredExactCertificate>,
	pub skipped: Vec<StructuredSkippedCandidate>,
}
impl StructuredZxReport {
	#[must_use]
	pub const fn claim(&self) -> &crate::ScopedClaim {
		&self.claim
	}
}

#[cfg(feature = "workers")]
impl StructuredZxReport {
	pub(super) const fn new(snapshot: ssa::SnapshotId) -> Self {
		Self {
			claim: crate::ScopedClaim::unchanged(crate::OptimizerSnapshot::Structured(snapshot)),
			accepted: Vec::new(),
			skipped: Vec::new(),
		}
	}
}

pub(super) fn budget(reason: &'static str) -> StructuredWorkerError {
	LanguageError::Budget(reason).into()
}
pub(super) fn constants(
	program: &ssa::VerifiedProgram,
	captures: &[ScalarValue],
) -> BTreeMap<ValueId, ScalarValue> {
	program
		.blocks()
		.iter()
		.flat_map(|block| &block.instructions)
		.filter_map(|item| {
			if let (K::Constant(value), [result]) = (&item.kind, item.results.as_slice()) {
				Some((result.id, *value))
			} else if let (K::Capture { index, .. }, [result]) =
				(&item.kind, item.results.as_slice())
			{
				captures.get(*index).map(|value| (result.id, *value))
			} else {
				None
			}
		})
		.collect()
}
pub(super) fn source(
	block: ssa::BlockId,
	instruction: usize,
	item: &ssa::Instruction,
) -> Result<StructuredOccurrence> {
	Ok(StructuredOccurrence {
		block,
		instruction,
		memory: exact::memory_result(item)?,
		span: item.span,
	})
}
pub(super) fn check_input(program: &ssa::VerifiedProgram) -> Result<()> {
	let bytes = program
		.retained_bytes()
		.map_err(LanguageError::from)?
		.checked_mul(8)
		.ok_or_else(|| budget("worker IR storage"))?;
	let instructions = program.blocks().iter().try_fold(0usize, |count, block| {
		count
			.checked_add(block.instructions.len())
			.ok_or_else(|| budget("worker IR instructions"))
	})?;
	if bytes > 64 * 1024 * 1024 || instructions > 16_384 {
		return Err(budget("worker IR storage"));
	}
	Ok(())
}
pub(super) fn interface(gates: &[ResolvedGate]) -> Vec<(Wire, ssa::Place)> {
	let mut wires = Vec::new();
	for gate in gates {
		for (wire, place) in gate.wires.iter().zip(&gate.places) {
			if !wires.iter().any(|(item, _)| item == wire) {
				wires.push((*wire, place.clone()));
			}
		}
	}
	wires
}
pub(super) fn static_wires(interface: &[(Wire, ssa::Place)]) -> Vec<Wire> {
	interface.iter().map(|(w, _)| *w).collect()
}
pub(super) fn as_sequence(gates: &[ResolvedGate], wires: &[Wire]) -> Option<Sequence> {
	let mut operations = Vec::new();
	for gate in gates {
		if !gate.arguments.is_empty() {
			return None;
		}
		let kind = match (gate.gate, gate.inverse) {
			(G::Id, _) => continue,
			(G::H, _) => M::H,
			(G::X, _) => M::X,
			(G::Y, _) => M::Y,
			(G::Z, _) => M::Z,
			(G::Swap, _) => M::Swap,
			(G::S, false) => M::S,
			(G::S, true) => M::Sdg,
			(G::T, false) => M::T,
			(G::T, true) => M::Tdg,
			_ => return None,
		};
		let indices = gate
			.wires
			.iter()
			.map(|wire| wires.iter().position(|item| item == wire))
			.collect::<Option<Vec<_>>>()?;
		let controls = indices
			.iter()
			.zip(&gate.controls)
			.map(|(&qubit, &positive)| quest_math::Control { qubit, positive })
			.collect();
		let targets = indices.get(gate.controls.len()..)?.to_vec();
		operations.push(Operation {
			gate: kind,
			targets,
			controls,
		});
	}
	Some(Sequence {
		qubits: wires.len(),
		operations,
	})
}
pub(super) fn lower_operation(
	operation: &Operation,
	wires: &[Wire],
	span: Option<SourceSpan>,
) -> Result<Vec<ResolvedGate>> {
	if operation.gate == M::W {
		// Every scalar omega is retained as the exact chronological word H,S,H,S,H,S.
		let target = (0..wires.len())
			.find(|q| !operation.controls.iter().any(|c| c.qubit == *q))
			.ok_or(LanguageError::Unsupported(
				"fully controlled scalar worker phase",
			))?;
		let mut output = Vec::new();
		for gate in [M::H, M::S, M::H, M::S, M::H, M::S] {
			output.extend(lower_operation(
				&Operation {
					gate,
					targets: vec![target],
					controls: operation.controls.clone(),
				},
				wires,
				span,
			)?);
		}
		return Ok(output);
	}
	let (kind, inverse) = match operation.gate {
		M::H => (G::H, false),
		M::X | M::Cx => (G::X, false),
		M::Y => (G::Y, false),
		M::Z | M::Cz => (G::Z, false),
		M::S => (G::S, false),
		M::Sdg => (G::S, true),
		M::T => (G::T, false),
		M::Tdg => (G::T, true),
		M::Swap => (G::Swap, false),
		M::W => return Err(LanguageError::Unsupported("worker scalar phase").into()),
	};
	let mut controls = operation.controls.clone();
	let targets = if matches!(operation.gate, M::Cx | M::Cz) {
		let [control, target] = operation.targets.as_slice() else {
			return Err(LanguageError::Unsupported("worker binary signature").into());
		};
		controls.push(quest_math::Control {
			qubit: *control,
			positive: true,
		});
		vec![*target]
	} else {
		operation.targets.clone()
	};
	let operands = controls
		.iter()
		.map(|c| c.qubit)
		.chain(targets)
		.map(|q| {
			wires
				.get(q)
				.copied()
				.ok_or(LanguageError::Unsupported("worker wire"))
		})
		.collect::<std::result::Result<Vec<_>, _>>()?;
	Ok(vec![ResolvedGate {
		gate: kind,
		arguments: vec![],
		parameters: vec![],
		places: Vec::new(),
		wires: operands,
		controls: controls.iter().map(|c| c.positive).collect(),
		inverse,
		span,
	}])
}
pub(super) fn lower(
	sequence: &Sequence,
	wires: &[Wire],
	span: Option<SourceSpan>,
	limits: Limits,
) -> Result<Vec<ResolvedGate>> {
	let count = sequence
		.operations
		.iter()
		.try_fold(0usize, |count, operation| {
			count
				.checked_add(if operation.gate == M::W { 6 } else { 1 })
				.filter(|count| *count <= 8192)
				.ok_or_else(|| budget("worker lowered gates"))
		})?;
	let mut gates = Vec::new();
	gates
		.try_reserve_exact(count)
		.map_err(|_| budget("worker lowering allocation"))?;
	for operation in &sequence.operations {
		gates.extend(lower_operation(operation, wires, span)?);
	}
	let reconstructed =
		as_sequence(&gates, wires).ok_or(LanguageError::Unsupported("worker lowering"))?;
	quest_math::verify_exact(
		&reconstructed,
		sequence,
		Limits {
			gates: 8192,
			..limits
		},
	)?;
	Ok(gates)
}
pub(super) fn emit(
	gates: Vec<ResolvedGate>,
	wires: &[(Wire, ssa::Place)],
	source: &ssa::Instruction,
	allocator: &mut ssa::ValueAllocator,
) -> Result<(Vec<ssa::Instruction>, Vec<ValueId>, ValueId)> {
	let mut memory = source
		.kind
		.memory()
		.ok_or(LanguageError::Unsupported("worker memory"))?;
	let mut output = Vec::new();
	let mut ids = Vec::new();
	for mut gate in gates {
		gate.places = gate
			.wires
			.iter()
			.map(|wire| {
				wires
					.iter()
					.find(|(item, _)| item == wire)
					.map(|(_, p)| p.clone())
					.ok_or(LanguageError::Unsupported("worker wire"))
			})
			.collect::<std::result::Result<_, _>>()?;
		let value = allocator
			.allocate(ssa::Type::Memory)
			.map_err(LanguageError::from)?;
		let mut instruction = exact::emit(gate, source, memory);
		memory = value.id;
		instruction.results = vec![value];
		ids.push(memory);
		output.push(instruction);
	}
	Ok((output, ids, memory))
}
