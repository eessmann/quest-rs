//! Synthesize static rotations and scope each certificate to its edited graph.
use super::super::common::{StructuredRotationCertificate, StructuredSynthesisReport};
use super::super::synthesis::{RotationCounter, synthesize_gate};
use super::{
	Error, G, K, LanguageError, Limits, OptimizerSnapshot, PassClaim, Replacement, Result,
	ScalarValue, ScopedClaim, StructuredOccurrence, StructuredWorkerError, VerifiedProgram, Window,
	budget, editor, lower,
};
use crate::{
	Angle, RBig, RotationGenerator,
	structured::edit::{Item, ResolvedGate},
};
use quest_language::ssa::{BlockId, GateModifier, Instruction, LinearType, Program, ValueId};
use quest_language::vm::{Interpreter, InterpreterLimits, RunInputs};
use std::collections::BTreeMap;

pub fn trace_count(
	program: &VerifiedProgram,
	captures: &[ScalarValue],
	steps: usize,
) -> Option<usize> {
	if program.requirements().payload() || program.requirements().oracle() {
		return None;
	}
	let mut backend = RotationCounter::default();
	Interpreter::new(InterpreterLimits {
		steps,
		call_frames: 64,
		storage_bytes: 64 * 1024 * 1024,
	})
	.run(program, &mut backend, &RunInputs::default(), captures)
	.ok()?;
	Some(backend.rotations)
}

// Verified gate calls return one value per operand, including external
// controls. All non-scalar widths must agree, so they describe one broadcast.
fn broadcast_lanes(call: &Instruction) -> Option<usize> {
	call.linear_results
		.iter()
		.try_fold(1, |lanes, value| match &value.ty {
			LinearType::Qubit => Some(lanes),
			LinearType::Register { width, out }
				if out.is_empty() && (lanes == 1 || lanes == *width) =>
			{
				Some(*width)
			}
			_ => None,
		})
}

// When a concrete trace is unavailable, count the longest acyclic path.
// Every rotation in the verified input must have a certificate before this
// fallback runs. A back edge or unknown call multiplicity invalidates it.
struct Paths<'a> {
	program: &'a Program,
	counts: BTreeMap<BlockId, Option<usize>>,
}
impl Paths<'_> {
	fn visit(&mut self, id: BlockId, depth: usize) -> Option<usize> {
		if depth > 256 {
			return None;
		}
		if let Some(count) = self.counts.get(&id) {
			return *count;
		}
		self.counts.insert(id, None);
		let block = self.program.blocks.get(id.index())?;
		let mut total = 0usize;
		let next = depth.checked_add(1)?;
		for item in &block.instructions {
			match &item.kind {
				K::Measure | K::Reset | K::Payload { .. } => return None,
				K::Gate {
					gate: G::Rx | G::Ry | G::Rz,
					..
				} => total = total.checked_add(1)?,
				K::Call {
					region, modifiers, ..
				} => {
					let callee = self.program.regions.get(region.index())?;
					if callee.oracle.is_some()
						|| modifiers
							.iter()
							.any(|m| matches!(m, GateModifier::Power(_)))
					{
						return None;
					}
					// Procedures receive whole registers in one invocation.
					let lanes = if callee.gate {
						broadcast_lanes(item)?
					} else {
						1
					};
					let body = self.visit(callee.entry, next)?;
					total = total.checked_add(body.checked_mul(lanes)?)?;
				}
				_ => {}
			}
		}
		let mut longest = 0;
		for edge in block.terminator.as_ref()?.edges() {
			longest = longest.max(self.visit(edge.target, next)?);
		}
		let count = total.checked_add(longest)?;
		self.counts.insert(id, Some(count));
		Some(count)
	}
}
fn path_count(program: &Program) -> Option<usize> {
	let entry = program.regions.get(program.entry.index())?.entry;
	Paths {
		program,
		counts: BTreeMap::new(),
	}
	.visit(entry, 0)
}

fn exact_values<'a>(
	source: &VerifiedProgram,
	exact_captures: &'a BTreeMap<usize, Angle>,
) -> BTreeMap<ValueId, &'a Angle> {
	let mut exact_values = BTreeMap::new();
	for item in source.blocks().iter().flat_map(|b| &b.instructions) {
		let exact = match &item.kind {
			K::Capture { index, .. } => exact_captures.get(index),
			K::GateParameter { value } => exact_values.get(value).copied(),
			_ => None,
		};
		if let (Some(exact), Some(result)) = (exact, item.results.first()) {
			exact_values.insert(result.id, exact);
		}
	}
	exact_values
}

fn operator_error_bound(
	source: &VerifiedProgram,
	captures: &[ScalarValue],
	epsilon: f64,
	limits: Limits,
) -> Result<Option<RBig>> {
	let tolerance = quest_math::dyadic_from_bits(epsilon.to_bits(), limits)?;
	Ok(trace_count(source, captures, 1_000_000)
		.or_else(|| path_count(source.program()))
		.map(|n| std::ops::Mul::mul(tolerance, RBig::from(n))))
}

fn request_seed(seed: u64, index: usize) -> Result<u64> {
	if index >= 32 {
		return Err(budget("synthesis requests"));
	}
	seed.checked_add(u64::try_from(index).map_err(|_| budget("worker seed"))?)
		.ok_or_else(|| budget("worker seed"))
}

const fn rotation(
	item: &Item,
	block: BlockId,
	instruction: usize,
) -> Result<Option<(&ResolvedGate, u64)>> {
	let (kind, span) = match item {
		Item::Gate(gate) => (gate.gate, gate.span),
		Item::Unbound { gate, span } => (*gate, *span),
		_ => return Ok(None),
	};
	if !matches!(kind, G::Rx | G::Ry | G::Rz) {
		return Ok(None);
	}
	if let Item::Gate(gate) = item
		&& let [bits] = gate.parameters.as_slice()
	{
		return Ok(Some((gate, *bits)));
	}
	Err(StructuredWorkerError::Unbound(StructuredOccurrence {
		block,
		instruction,
		span,
	}))
}

pub fn synthesize_rotations(
	source: &VerifiedProgram,
	captures: &[ScalarValue],
	exact_captures: &BTreeMap<usize, Angle>,
	client: &impl RotationGenerator,
	epsilon: f64,
	seed: u64,
	limits: Limits,
) -> Result<(VerifiedProgram, StructuredSynthesisReport)> {
	if !epsilon.is_finite() || epsilon <= 0.0 || epsilon >= 1.0 {
		return Err(LanguageError::Unsupported("synthesis tolerance must lie in (0,1)").into());
	}
	let mut editor = editor(source, captures, super::admit(source)?)?;
	let exact_values = exact_values(source, exact_captures);

	let mut plans = Vec::new();
	let mut proofs = Vec::new();
	let mut count = 0usize;
	for block in source.blocks() {
		let handle = source.block_handle(block.id).ok_or(Error::InvalidId)?;
		let view = editor.block(handle)?;
		for (instruction, item) in view.items() {
			let Some((gate, bits)) = rotation(item, block.id, instruction)? else {
				continue;
			};
			let request_seed = request_seed(seed, proofs.len())?;
			editor.work().charge(gate.wires.len())?;
			let certificate = synthesize_gate(
				gate,
				bits,
				gate.arguments
					.first()
					.and_then(|v| exact_values.get(v))
					.copied(),
				client,
				epsilon,
				request_seed,
				limits,
			)?;
			let mut interface = gate.wires.clone();
			// The certificate has one target followed by caller-ordered controls.
			let target = interface.pop().ok_or(Error::InvalidId)?;
			interface.insert(0, target);
			let gates = lower(
				certificate.sequence(),
				&interface,
				(gate.origin, gate.span),
				limits,
			)?;
			editor.work().charge(gates.len())?;
			count = count
				.checked_add(gates.len())
				.filter(|&n| n <= 16_384)
				.ok_or_else(|| budget("worker output"))?;
			plans.push(Window {
				block: handle,
				positions: vec![instruction],
				replacement: Replacement::Gates(gates),
				interface: Some(interface.clone()),
			});
			proofs.push((interface, request_seed, certificate));
		}
	}
	let mut report = StructuredSynthesisReport {
		claim: ScopedClaim::unchanged(OptimizerSnapshot::Structured(source.snapshot())),
		rotations: Vec::with_capacity(proofs.len()),
		operator_error_bound: None,
	};
	if plans.is_empty() {
		return Ok((source.clone(), report));
	}
	let edited = editor.apply(plans)?;
	if proofs.len() != edited.rewrites.len() {
		return Err(Error::InvalidId.into());
	}
	for ((interface, seed, certificate), rewrite) in proofs.into_iter().zip(edited.rewrites) {
		let [occurrence] = rewrite.inputs.try_into().map_err(|_| Error::InvalidId)?;
		report.rotations.push(StructuredRotationCertificate {
			occurrence,
			interface: interface.into_iter().map(|w| (w.slot, w.index)).collect(),
			seed,
			certificate,
			outputs: rewrite.outputs,
		});
	}
	report.operator_error_bound = operator_error_bound(source, captures, epsilon, limits)?;
	let kind = if report.operator_error_bound.is_some() {
		PassClaim::GlobalCertified
	} else {
		PassClaim::LocalCertified
	};
	report.claim = report.claim.changed(
		OptimizerSnapshot::Structured(edited.program.snapshot()),
		kind,
	);
	Ok((edited.program, report))
}
