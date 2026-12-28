//! Synthesize static rotations and scope each certificate to its edited graph.
use super::super::common::{StructuredRotationCertificate, StructuredSynthesisReport};
use super::super::synthesis::{RotationCounter, synthesize_gate};
use super::{
	Error, G, K, LanguageError, Limits, OptimizerSnapshot, PassClaim, Replacement, Result,
	ScalarValue, ScopedClaim, StructuredOccurrence, StructuredWorkerError, VerifiedProgram, Window,
	budget, editor, lower,
};
use crate::structured::{
	edit::{Editor, Graph},
	exact::Budget,
};
use crate::{
	Angle, RBig, RotationGenerator,
	structured::edit::{Item, ResolvedGate},
};
use quest_language::ssa::{BlockId, ValueId};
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

fn exact_values<'a>(
	source: &impl Graph,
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
	let pass = crate::StructuredRotationSynthesisPass {
		client,
		epsilon_per_rotation: epsilon,
		seed,
		limits,
	};
	pass.validate_tolerance()?;
	let editor = editor(source, captures, super::admit(source)?)?;
	let (output, (report, _)) = pass.apply(
		source,
		editor,
		exact_captures,
		|_| Ok(0),
		|_, _, _| {
			trace_count(source, captures, 1_000_000)
				.or_else(|| super::counts::path_count(source.program()))
		},
	)?;
	Ok((output, report))
}

impl<Gn: RotationGenerator> crate::StructuredRotationSynthesisPass<'_, Gn> {
	pub(in crate::structured::workers) fn validate_tolerance(&self) -> Result<()> {
		let epsilon = self.epsilon_per_rotation;
		if !epsilon.is_finite() || epsilon <= 0.0 || epsilon >= 1.0 {
			return Err(LanguageError::Unsupported("synthesis tolerance must lie in (0,1)").into());
		}
		Ok(())
	}

	pub(in crate::structured::workers) fn apply<P: Graph + Clone>(
		self,
		source: &P,
		mut editor: Editor<'_, P>,
		exact_captures: &BTreeMap<usize, Angle>,
		growth_work: impl FnOnce(usize) -> Result<usize>,
		count_edits: impl FnOnce(&P, &[StructuredRotationCertificate], &mut Budget) -> Option<usize>,
	) -> Result<(P, (StructuredSynthesisReport, usize))> {
		let Self {
			client,
			epsilon_per_rotation: epsilon,
			seed,
			limits,
		} = self;
		let exact_values = exact_values(source, exact_captures);

		let mut plans = Vec::new();
		let mut proofs = Vec::new();
		let mut count = 0usize;
		let mut growth = 0usize;
		for block in source.blocks() {
			let handle = source.handle(block.id).ok_or(Error::InvalidId)?;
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
				growth = growth
					.checked_add(gates.len().saturating_sub(1))
					.ok_or(Error::WorkLimit)?;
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
			return Ok((source.clone(), (report, editor.work().used)));
		}
		// Include all positive growth before the first candidate copy.
		// A simultaneous deletion can occur in a later verification batch.
		editor.work().charge(growth_work(growth)?)?;
		let limit = editor.work().limit;
		let edited = editor.apply(plans)?;
		let mut work = Budget {
			limit,
			used: edited.work,
		};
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
		let tolerance = quest_math::dyadic_from_bits(epsilon.to_bits(), limits)?;
		report.operator_error_bound = count_edits(&edited.program, &report.rotations, &mut work)
			.map(|n| std::ops::Mul::mul(tolerance, RBig::from(n)));
		let kind = if report.operator_error_bound.is_some() {
			PassClaim::GlobalCertified
		} else {
			PassClaim::LocalCertified
		};
		report.claim = report.claim.changed(
			OptimizerSnapshot::Structured(edited.program.snapshot()),
			kind,
		);
		Ok((edited.program, (report, work.used)))
	}
}
