//! Single-qubit rotation synthesis for verified structured SSA.
use super::super::exact::{self, Context, ResolvedGate};
use super::super::{Program, ScalarValue, Verified};
use super::common::{
	StructuredRotationCertificate, StructuredSynthesisReport, StructuredWorkerError, budget,
	check_input, constants, emit, interface, lower, source, static_wires,
};
use crate::{LanguageError, RBig};
use quest_language::{
	GateKind as G,
	semantic::CompileLimits,
	ssa::{self, InstructionKind as K},
};
use quest_math::{ApproxCertificate, Limits};
use std::collections::BTreeMap;

type Result<T> = std::result::Result<T, StructuredWorkerError>;

#[derive(Default)]
pub(super) struct RotationCounter {
	pub(super) rotations: usize,
}
#[derive(Debug, thiserror::Error)]
#[error("quantum observation or trace count overflow prevents a deterministic bound")]
pub(super) struct UnprovedTrace;
impl quest_language::vm::QuantumBackend for RotationCounter {
	type Error = UnprovedTrace;
	fn apply_gate(
		&mut self,
		request: quest_language::vm::GateRequest<'_>,
	) -> std::result::Result<(), Self::Error> {
		if matches!(request.gate, G::Rx | G::Ry | G::Rz) {
			self.rotations = self.rotations.checked_add(1).ok_or(UnprovedTrace)?;
		}
		Ok(())
	}
	fn measure(&mut self, _: usize) -> std::result::Result<bool, Self::Error> {
		Err(UnprovedTrace)
	}
	fn reset(&mut self, _: usize) -> std::result::Result<(), Self::Error> {
		Err(UnprovedTrace)
	}
	fn barrier(&mut self, _: &[usize]) -> std::result::Result<(), Self::Error> {
		Ok(())
	}
}
pub(super) fn trace_count(
	program: &ssa::VerifiedProgram,
	captures: &[ScalarValue],
	steps: usize,
) -> Option<usize> {
	use quest_language::vm::{Interpreter, InterpreterLimits, RunInputs};
	// Reachable payloads and captured bodies have no composable norm proof.
	if program.requirements().payload() || program.requirements().oracle() {
		return None;
	}
	let mut backend = RotationCounter::default();
	// Quantum gates cannot affect classical execution without an observation.
	// Completing this bounded trace proves the same count for every quantum input.
	Interpreter::new(InterpreterLimits {
		steps,
		call_frames: 64,
		storage_bytes: 64 * 1024 * 1024,
	})
	.run(program, &mut backend, &RunInputs::default(), captures)
	.ok()?;
	Some(backend.rotations)
}
fn bound(
	program: &ssa::Program,
	weights: &BTreeMap<ssa::BlockId, usize>,
	epsilon: &RBig,
) -> Option<RBig> {
	// Memoization on both call and CFG dependencies detects back edges; no unproved loop multiplicity.
	fn visit(
		id: ssa::BlockId,
		program: &ssa::Program,
		weights: &BTreeMap<ssa::BlockId, usize>,
		memo: &mut BTreeMap<ssa::BlockId, Option<usize>>,
		depth: usize,
	) -> Option<usize> {
		if depth > 256 {
			return None;
		}
		if let Some(value) = memo.get(&id) {
			return *value;
		}
		memo.insert(id, None);
		let block = program.blocks.get(id.index())?;
		let mut count = *weights.get(&id).unwrap_or(&0);
		for item in &block.instructions {
			match &item.kind {
				K::Measure { .. } | K::Reset { .. } | K::Payload { .. } => return None,
				K::Call { modifiers, .. }
					if modifiers
						.iter()
						.any(|m| matches!(m, ssa::GateModifier::Power(_))) =>
				{
					return None;
				}
				K::Call { region, .. } => {
					let callee = program.regions.get(region.index())?;
					// Captured oracles have empty SSA placeholder regions. Their
					// numerical bodies have no composed unitary/norm certificate,
					// so summing local errors through them is not justified.
					if callee.oracle.is_some() {
						return None;
					}
					count = count.checked_add(visit(
						callee.entry,
						program,
						weights,
						memo,
						depth.checked_add(1)?,
					)?)?;
				}
				_ => {}
			}
		}
		let mut longest = 0usize;
		for edge in block.terminator.as_ref()?.edges() {
			longest = longest.max(visit(
				edge.target,
				program,
				weights,
				memo,
				depth.checked_add(1)?,
			)?);
		}
		count = count.checked_add(longest)?;
		memo.insert(id, Some(count));
		Some(count)
	}
	let entry = program.regions.get(program.entry.index())?.entry;
	let count = visit(entry, program, weights, &mut BTreeMap::new(), 0)?;
	Some(std::ops::Mul::mul(epsilon, RBig::from(count)))
}
pub(super) fn synthesize_gate(
	resolved: &ResolvedGate,
	bits: u64,
	exact_angle: Option<&crate::Angle>,
	client: &impl crate::RotationGenerator,
	epsilon: f64,
	seed: u64,
	limits: Limits,
) -> Result<quest_math::ControlledApproxCertificate> {
	let angle = if resolved.inverse {
		(-f64::from_bits(bits)).to_bits()
	} else {
		bits
	};
	let axis = match resolved.gate {
		G::Rx => quest_math::Axis::X,
		G::Ry => quest_math::Axis::Y,
		_ => quest_math::Axis::Z,
	};
	let certificate: ApproxCertificate = crate::generator::generate_checked(
		client,
		&quest_math::Target {
			axis,
			angle: if let Some(exact) = exact_angle {
				crate::workers::target_angle(
					&if resolved.inverse {
						exact
							.negated()
							.map_err(crate::Error::from)
							.map_err(LanguageError::from)?
					} else {
						exact.clone()
					},
					limits,
				)?
			} else {
				quest_math::AngleTarget::DyadicRadians { bits: angle }
			},
		},
		epsilon,
		seed,
		limits,
	)?;
	let controls = resolved
		.controls
		.iter()
		.enumerate()
		.map(|(i, &positive)| {
			Ok(quest_math::Control {
				qubit: i.checked_add(1).ok_or_else(|| budget("control index"))?,
				positive,
			})
		})
		.collect::<Result<Vec<_>>>()?;
	let certificate = quest_math::lift_controlled_rotation(
		&certificate,
		resolved.wires.len(),
		0,
		&controls,
		limits,
	)?;
	Ok(certificate)
}

impl Program<Verified> {
	/// Synthesize every bound Rx/Ry/Rz occurrence using a full-phase local certificate.
	/// Static nonaliased operands and constant parameters are required; classical
	/// optimization can expose constants first. Source syntax remains the export authority.
	/// # Errors
	/// Rejects unbound rotations, worker/certificate failures and bounded edit resources.
	#[expect(
		clippy::too_many_lines,
		reason = "Keep candidate generation, exact-target certification and SSA publication in one transaction"
	)]
	pub fn synthesize_rotations(
		self,
		client: &impl crate::RotationGenerator,
		epsilon: f64,
		seed: u64,
		limits: Limits,
	) -> Result<(Self, StructuredSynthesisReport)> {
		if !epsilon.is_finite() || epsilon <= 0.0 || epsilon >= 1.0 {
			return Err(LanguageError::Unsupported("synthesis tolerance must lie in (0,1)").into());
		}
		check_input(self.ssa())?;
		let input = self.ssa().snapshot();
		let multiplicity = trace_count(self.ssa(), self.captures(), 1_000_000);
		let mut exact_values = BTreeMap::new();
		for instruction in self.ssa().blocks().iter().flat_map(|b| &b.instructions) {
			let exact = match &instruction.kind {
				K::Capture { index, .. } => self.exact_captures().get(index).cloned(),
				K::GateParameter { value } => exact_values.get(value).cloned(),
				_ => None,
			};
			if let (Some(exact), Some(result)) = (exact, instruction.results.first()) {
				exact_values.insert(result.id, exact);
			}
		}
		let constants = constants(self.ssa(), self.captures());
		self.transform_ssa(|verified| {
			let snapshot = verified.snapshot();
			let mut program = verified.program().clone();
			let mut allocator = program
				.value_allocator(CompileLimits::default())
				.map_err(LanguageError::from)?;
			let mut replacements = BTreeMap::new();
			let mut report = StructuredSynthesisReport {
				claim: crate::ScopedClaim::unchanged(crate::OptimizerSnapshot::Structured(
					snapshot,
				)),
				rotations: Vec::new(),
				operator_error_bound: None,
			};
			let mut weights = BTreeMap::new();
			let context = Context {
				slots: &program.slots,
				constants: &constants,
			};
			let mut output_count = 0usize;
			for block in &mut program.blocks {
				let mut output = Vec::new();
				for (position, item) in block.instructions.iter().enumerate() {
					if !matches!(
						item.kind,
						K::Gate {
							gate: G::Rx | G::Ry | G::Rz,
							..
						}
					) {
						output.push(item.clone());
						continue;
					}
					let occurrence = source(block.id, position, item)?;
					let resolved = exact::gate(item, &context)
						.ok_or_else(|| StructuredWorkerError::Unbound(occurrence.clone()))?;
					let [bits] = resolved.parameters.as_slice() else {
						return Err(StructuredWorkerError::Unbound(occurrence));
					};
					if report.rotations.len() >= 32 {
						return Err(budget("synthesis requests"));
					}
					let request_seed = seed
						.checked_add(
							u64::try_from(report.rotations.len())
								.map_err(|_| budget("worker seed"))?,
						)
						.ok_or_else(|| budget("worker seed"))?;
					let certificate = synthesize_gate(
						&resolved,
						*bits,
						resolved
							.arguments
							.first()
							.and_then(|value| exact_values.get(value)),
						client,
						epsilon,
						request_seed,
						limits,
					)?;
					let mut wires = interface(std::slice::from_ref(&resolved));
					let target = wires
						.pop()
						.ok_or(LanguageError::Unsupported("rotation target"))?;
					wires.insert(0, target);
					let gates = lower(
						certificate.sequence(),
						&static_wires(&wires),
						item.span,
						limits,
					)?;
					output_count = output_count
						.checked_add(gates.len())
						.ok_or_else(|| budget("worker output"))?;
					if output_count > 16_384 {
						return Err(budget("worker output"));
					}
					let (instructions, ids, memory) = emit(gates, &wires, item, &mut allocator)?;
					output.extend(instructions);
					replacements.insert(occurrence.memory, memory);
					let count = weights.entry(block.id).or_insert(0usize);
					*count = count
						.checked_add(1)
						.ok_or_else(|| budget("rotation weights"))?;
					report.rotations.push(StructuredRotationCertificate {
						occurrence,
						interface: wires.into_iter().map(|(_, p)| p).collect(),
						seed: request_seed,
						certificate,
						outputs: ids,
					});
				}
				block.instructions = output;
			}
			if report.rotations.is_empty() {
				return Ok((verified, report));
			}
			exact::remap(
				&mut program,
				&replacements,
				&mut exact::Budget {
					used: 0,
					limit: 2_000_000,
				},
			)?;
			let epsilon = quest_math::dyadic_from_bits(epsilon.to_bits(), limits)?;
			report.operator_error_bound = multiplicity
				.map(|count| std::ops::Mul::mul(&epsilon, RBig::from(count)))
				.or_else(|| bound(&program, &weights, &epsilon));
			let program = program
				.verify(CompileLimits::default())
				.map_err(LanguageError::from)?;
			let kind = if report.operator_error_bound.is_some() {
				crate::PassClaim::GlobalCertified
			} else {
				crate::PassClaim::LocalCertified
			};
			report.claim = report.claim.changed(
				crate::OptimizerSnapshot::Structured(program.snapshot()),
				kind,
			);
			Ok((program, report))
		})
		.and_then(|(mut program, report)| {
			let evidence = report
				.rotations
				.iter()
				.map(|rotation| {
					let certificate = rotation.certificate.base();
					Ok(crate::CompilationEvidence {
						scope: crate::EvidenceScope::HistoricalLocalCertificate,
						location: crate::EvidenceLocation::Structured {
							block: rotation.occurrence.block,
							instruction: rotation.occurrence.instruction,
							memory: rotation.occurrence.memory,
							interface: rotation.interface.clone(),
							outputs: rotation.outputs.clone(),
							input,
							output: program.ssa().snapshot(),
						},
						algorithm: client.algorithm().into(),
						seed: rotation.seed,
						target: certificate.target().clone(),
						candidate: certificate.candidate().clone(),
						epsilon_bits: certificate.epsilon_bits(),
						limits,
					})
				})
				.collect::<Result<Vec<_>>>()?;
			if report.claim().kind() != crate::PassClaim::Unchanged
				&& let Ok(step) = crate::PortableScopedClaim::from_scoped(*report.claim())
			{
				let _ = program
					.state
					.provenance
					.advance(step, report.operator_error_bound());
			}
			Ok((program.retain_compilation_evidence(evidence)?, report))
		})
	}
}
