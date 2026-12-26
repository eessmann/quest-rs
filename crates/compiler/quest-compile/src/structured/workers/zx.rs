//! Exact structured SSA window optimization via the optional ZX worker.
use super::super::exact::{self, Context, ResolvedGate};
use super::super::{Program, Verified};
use super::common::{
	StructuredExactCertificate, StructuredSkippedCandidate, StructuredWorkerError,
	StructuredZxReport, as_sequence, budget, check_input, constants, emit, interface, lower,
	source, static_wires,
};
use crate::LanguageError;
use crate::optimizer::Client;
use quest_language::{
	semantic::CompileLimits,
	ssa::{self, InstructionKind as K, ValueId},
};
use quest_math::Limits;
use std::collections::BTreeMap;

type Result<T> = std::result::Result<T, StructuredWorkerError>;

#[cfg(feature = "workers")]
impl Program<Verified> {
	/// Request exactly checked ZX candidates for static Clifford+T windows.
	/// Effects, calls, dynamic operands and parameters stop a window. Failed,
	/// unsupported or unprofitable candidates keep all original instructions.
	/// # Errors
	/// Rejects bounded edit resource exhaustion or failed final SSA verification.
	pub fn optimize_zx(
		self,
		client: &Client,
		seed: u64,
		limits: Limits,
	) -> Result<(Self, StructuredZxReport)> {
		let snapshot = self.ssa().snapshot();
		if let Err(error) = check_input(self.ssa()) {
			return Ok((
				self,
				StructuredZxReport {
					skipped: vec![StructuredSkippedCandidate {
						occurrences: vec![],
						reason: error.to_string(),
					}],
					..StructuredZxReport::new(snapshot)
				},
			));
		}
		let constants = constants(self.ssa(), self.captures());
		self.transform_ssa(|verified| {
			let snapshot = verified.snapshot();
			let mut program = verified.program().clone();
			let allocator = program
				.value_allocator(CompileLimits::default())
				.map_err(LanguageError::from)?;
			let mut edit = ZxEdit {
				context: Context {
					slots: &program.slots,
					constants: &constants,
				},
				client,
				seed,
				limits,
				requests: 0,
				allocator,
				replacements: BTreeMap::new(),
				report: StructuredZxReport::new(snapshot),
			};
			for block in &mut program.blocks {
				edit.block(block)?;
			}
			let ZxEdit {
				replacements,
				mut report,
				..
			} = edit;
			if report.accepted.is_empty() {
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
			let program = program
				.verify(CompileLimits::default())
				.map_err(LanguageError::from)?;
			report.claim = report.claim.changed(
				crate::OptimizerSnapshot::Structured(program.snapshot()),
				crate::PassClaim::ExactReplayed,
			);
			Ok((program, report))
		})
		.map(|(mut program, report)| {
			if report.claim().kind() != crate::PassClaim::Unchanged
				&& let Ok(step) = crate::PortableScopedClaim::from_scoped(*report.claim())
			{
				let _ = program.state.provenance.advance(step, None);
			}
			(program, report)
		})
	}
}

#[cfg(feature = "workers")]
fn scan_window(
	original: &[ssa::Instruction],
	offset: usize,
	context: &Context<'_>,
	limits: Limits,
	requests: u64,
) -> Result<(Vec<ResolvedGate>, Vec<usize>, usize)> {
	let mut gates = Vec::new();
	let mut positions = Vec::new();
	let mut end = offset;
	for (position, item) in original.iter().enumerate().skip(offset) {
		if gates.len() >= 128 || requests >= 32 {
			break;
		}
		if let Some(gate) = exact::gate(item, context) {
			gates.push(gate);
			let wires = interface(&gates);
			if wires.len() > limits.qubits.min(4)
				|| as_sequence(&gates, &static_wires(&wires)).is_none()
			{
				gates.pop();
				break;
			}
			positions.push(position);
		} else if gates.is_empty() || !matches!(item.kind, K::Constant(_)) {
			break;
		}
		end = position
			.checked_add(1)
			.ok_or_else(|| budget("window index"))?;
	}
	Ok((gates, positions, end))
}

#[cfg(feature = "workers")]
struct ZxEdit<'a> {
	context: Context<'a>,
	client: &'a Client,
	seed: u64,
	limits: Limits,
	requests: u64,
	allocator: ssa::ValueAllocator,
	replacements: BTreeMap<ValueId, ValueId>,
	report: StructuredZxReport,
}
#[cfg(feature = "workers")]
impl ZxEdit<'_> {
	fn block(&mut self, block: &mut ssa::Block) -> Result<()> {
		let original = std::mem::take(&mut block.instructions);
		let mut output = Vec::new();
		let mut offset = 0usize;
		while let Some(item) = original.get(offset) {
			let (gates, positions, end) =
				scan_window(&original, offset, &self.context, self.limits, self.requests)?;
			if gates.is_empty() {
				output.push(item.clone());
				offset = offset
					.checked_add(1)
					.ok_or_else(|| budget("window index"))?;
				continue;
			}
			let wires = interface(&gates);
			let sequence = as_sequence(&gates, &static_wires(&wires))
				.ok_or(LanguageError::Unsupported("ZX region"))?;
			let occurrences = positions
				.iter()
				.map(|&position| {
					source(
						block.id,
						position,
						original
							.get(position)
							.ok_or(LanguageError::Unsupported("ZX source"))?,
					)
				})
				.collect::<Result<Vec<_>>>()?;
			let request_seed = self
				.seed
				.checked_add(self.requests)
				.ok_or_else(|| budget("worker seed"))?;
			self.requests = self
				.requests
				.checked_add(1)
				.ok_or_else(|| budget("worker requests"))?;
			let candidate = self
				.client
				.optimize_zx(&sequence, request_seed, self.limits)
				.map_err(StructuredWorkerError::from)
				.and_then(|certificate| {
					let gates = lower(
						certificate.candidate(),
						&static_wires(&wires),
						item.span,
						self.limits,
					)?;
					Ok((certificate, gates))
				});
			let window = original
				.get(offset..end)
				.ok_or(LanguageError::Unsupported("ZX window"))?;
			match candidate {
				Ok((certificate, gates)) if gates.len() < positions.len() => {
					output.extend(
						window
							.iter()
							.filter(|item| matches!(item.kind, K::Constant(_)))
							.cloned(),
					);
					let (instructions, ids, memory) =
						emit(gates, &wires, item, &mut self.allocator)?;
					output.extend(instructions);
					for occurrence in &occurrences {
						self.replacements.insert(occurrence.memory, memory);
					}
					self.report.accepted.push(StructuredExactCertificate {
						occurrences,
						interface: wires.into_iter().map(|(_, p)| p).collect(),
						seed: request_seed,
						certificate,
						outputs: ids,
					});
				}
				result => {
					let reason = result.err().map_or_else(
						|| "candidate does not reduce logical gate count".into(),
						|error| error.to_string(),
					);
					self.report.skipped.push(StructuredSkippedCandidate {
						occurrences,
						reason,
					});
					output.extend_from_slice(window);
				}
			}
			offset = end;
		}
		block.instructions = output;
		Ok(())
	}
}
