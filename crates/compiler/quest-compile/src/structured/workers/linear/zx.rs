//! Submit bounded static windows in encounter order and replay each proof.
use super::super::common::as_sequence;
use super::{
	Error, K, Limits, LinearId, Occurrence, OptimizerSnapshot, PassClaim, Replacement, Result,
	ScalarValue, ScopedClaim, StructuredWorkerError, VerifiedProgram, Window, Wire, budget,
	descriptor, editor, replacement,
};
use crate::{optimizer::Client, structured::edit::View};
use quest_language::ssa::{BlockHandle, linear::Block};
use quest_math::{ExactCertificate, Sequence};

pub struct StructuredExactCertificate {
	pub occurrences: Vec<Occurrence>,
	pub interface: Vec<Wire>,
	pub seed: u64,
	pub certificate: ExactCertificate,
	pub outputs: Vec<LinearId>,
}

pub struct StructuredSkippedCandidate {
	pub occurrences: Vec<Occurrence>,
	pub reason: String,
}

pub struct StructuredZxReport {
	pub claim: ScopedClaim,
	pub accepted: Vec<StructuredExactCertificate>,
	pub skipped: Vec<StructuredSkippedCandidate>,
}

#[derive(Default)]
struct Selection {
	positions: Vec<usize>,
	interface: Vec<Wire>,
	operations: Vec<quest_math::Operation>,
}

impl Selection {
	fn push(&mut self, view: &View<'_>, index: usize, limit: usize) -> bool {
		let Some(gate) = view.gate(index) else {
			return false;
		};
		if gate.wires.len() > limit || self.positions.len() >= 128 {
			return false;
		}
		let mut interface = self.interface.clone();
		for &wire in &gate.wires {
			if !interface.contains(&wire) {
				interface.push(wire);
			}
		}
		if interface.len() > limit {
			return false;
		}
		let Some(sequence) = as_sequence(&[descriptor(gate)], &interface) else {
			return false;
		};
		self.positions.push(index);
		self.interface = interface;
		self.operations.extend(sequence.operations);
		true
	}
}

struct ZxEdit<'a> {
	client: &'a Client,
	seed: u64,
	limits: Limits,
	requests: u64,
	windows: Vec<Window>,
	proofs: Vec<(Vec<Wire>, u64, ExactCertificate)>,
	report: StructuredZxReport,
}
impl ZxEdit<'_> {
	fn block(&mut self, handle: BlockHandle, block: &Block, view: &View<'_>) -> Result<()> {
		let mut items = block.instructions.iter().enumerate().peekable();
		while self.requests < 32 && items.peek().is_some() {
			let mut selection = Selection::default();
			while let Some(&(index, item)) = items.peek() {
				if !matches!(item.kind, K::Constant(_) | K::Take { .. } | K::Put)
					&& !selection.push(view, index, self.limits.qubits.min(4))
				{
					break;
				}
				items.next();
			}
			let Selection {
				positions,
				interface,
				operations,
			} = selection;
			let Some(&first) = positions.first() else {
				items.next();
				continue;
			};
			let span = block.instructions.get(first).ok_or(Error::InvalidId)?.span;
			let seed = self
				.seed
				.checked_add(self.requests)
				.ok_or_else(|| budget("worker seed"))?;
			self.requests = self
				.requests
				.checked_add(1)
				.ok_or_else(|| budget("worker requests"))?;
			let input = Sequence {
				qubits: interface.len(),
				operations,
			};
			let candidate = self
				.client
				.optimize_zx(&input, seed, self.limits)
				.map_err(StructuredWorkerError::from)
				.and_then(|certificate| {
					let gates =
						replacement(certificate.candidate(), &interface, span, self.limits)?;
					Ok((certificate, gates))
				});
			match candidate {
				Ok((certificate, gates)) if gates.len() < positions.len() => {
					self.windows.push(Window {
						block: handle,
						positions,
						interface: Some(interface.clone()),
						replacement: Replacement::Gates(gates),
					});
					self.proofs.push((interface, seed, certificate));
				}
				other => {
					let reason = other.err().map_or_else(
						|| "candidate does not reduce logical gate count".into(),
						|error| error.to_string(),
					);
					let occurrences = positions
						.into_iter()
						.map(|instruction| {
							let op = block
								.instructions
								.get(instruction)
								.ok_or(Error::InvalidId)?;
							Ok(Occurrence {
								block: block.id,
								instruction,
								span: op.span,
							})
						})
						.collect::<Result<Vec<_>>>()?;
					self.report.skipped.push(StructuredSkippedCandidate {
						occurrences,
						reason,
					});
				}
			}
		}
		Ok(())
	}
}

pub fn optimize_zx(
	source: VerifiedProgram,
	captures: &[ScalarValue],
	client: &Client,
	seed: u64,
	limits: Limits,
) -> Result<(VerifiedProgram, StructuredZxReport)> {
	let mut report = StructuredZxReport {
		claim: ScopedClaim::unchanged(OptimizerSnapshot::Structured(source.snapshot())),
		accepted: Vec::new(),
		skipped: Vec::new(),
	};
	let admission = match super::admit(&source) {
		Ok(admission) => admission,
		Err(error) => {
			report.skipped.push(StructuredSkippedCandidate {
				occurrences: vec![],
				reason: error.to_string(),
			});
			return Ok((source, report));
		}
	};
	let mut editor = editor(&source, captures, admission)?;
	let mut edit = ZxEdit {
		client,
		seed,
		limits,
		requests: 0,
		windows: Vec::new(),
		proofs: Vec::new(),
		report,
	};
	for block in source.blocks() {
		let handle = source.block_handle(block.id).ok_or(Error::InvalidId)?;
		let view = editor.block(handle)?;
		editor.work().charge(block.instructions.len())?;
		edit.block(handle, block, &view)?;
	}
	let ZxEdit {
		windows,
		proofs,
		mut report,
		..
	} = edit;
	if windows.is_empty() {
		return Ok((source, report));
	}
	let edited = editor.apply(windows)?;
	if proofs.len() != edited.rewrites.len() {
		return Err(Error::InvalidId.into());
	}
	for ((interface, seed, certificate), rewrite) in proofs.into_iter().zip(edited.rewrites) {
		report.accepted.push(StructuredExactCertificate {
			occurrences: rewrite.inputs,
			interface,
			seed,
			certificate,
			outputs: rewrite.outputs,
		});
	}
	report.claim = report.claim.changed(
		OptimizerSnapshot::Structured(edited.program.snapshot()),
		PassClaim::ExactReplayed,
	);
	Ok((edited.program, report))
}
