//! Submit bounded static windows in encounter order and replay each proof.
use super::super::common::{
	StructuredExactCertificate, StructuredSkippedCandidate, StructuredZxReport, as_sequence,
};
use super::{
	Error, Limits, OptimizerSnapshot, PassClaim, Replacement, Result, ScalarValue, ScopedClaim,
	StructuredOccurrence, StructuredWorkerError, VerifiedProgram, Window, budget, editor, lower,
};
use crate::{
	optimizer::Client,
	structured::{
		edit::{Editor, Graph, Item, ResolvedGate, View},
		exact::Wire,
	},
};
use quest_language::ssa::BlockHandle;
use quest_math::{ExactCertificate, Sequence};

#[derive(Default)]
struct Selection {
	positions: Vec<usize>,
	interface: Vec<Wire>,
	operations: Vec<quest_math::Operation>,
}

impl Selection {
	fn push(&mut self, gate: &ResolvedGate, index: usize, limit: usize) -> bool {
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
		let Some(sequence) = as_sequence(std::slice::from_ref(gate), &interface) else {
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
	fn block<R>(&mut self, handle: BlockHandle, view: &View<'_, R>) -> Result<()> {
		let mut items = view.items().peekable();
		while self.requests < 32 && items.peek().is_some() {
			let mut selection = Selection::default();
			while let Some(&(index, item)) = items.peek() {
				match item {
					Item::Constant | Item::Wiring => (),
					Item::Gate(gate) if selection.push(gate, index, self.limits.qubits.min(4)) => {}
					_ => break,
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
			let source = view.gate(first).ok_or(Error::InvalidId)?;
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
					let gates = lower(
						certificate.candidate(),
						&interface,
						(source.origin, source.span),
						self.limits,
					)?;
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
							let op = view.gate(instruction).ok_or(Error::InvalidId)?;
							Ok(StructuredOccurrence {
								block: handle.id(),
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
	let admission = match super::admit(&source) {
		Ok(admission) => admission,
		Err(error) => {
			let report = StructuredZxReport::skipped(&source, &error);
			return Ok((source, report));
		}
	};
	let editor = editor(&source, captures, admission)?;
	let pass = crate::StructuredZxPass {
		client,
		seed,
		limits,
	};
	let (result, (report, _)) = pass.apply(&source, editor)?;
	Ok((result, report))
}
impl StructuredZxReport {
	fn new(source: &impl Graph) -> Self {
		Self {
			claim: ScopedClaim::unchanged(OptimizerSnapshot::Structured(source.snapshot())),
			accepted: Vec::new(),
			skipped: Vec::new(),
		}
	}

	pub(in crate::structured::workers) fn skipped(
		source: &impl Graph,
		error: &StructuredWorkerError,
	) -> Self {
		let mut report = Self::new(source);
		report.skipped.push(StructuredSkippedCandidate {
			occurrences: vec![],
			reason: error.to_string(),
		});
		report
	}
}

impl crate::StructuredZxPass<'_> {
	pub(in crate::structured::workers) fn apply<P: Graph + Clone>(
		self,
		source: &P,
		mut editor: Editor<'_, P>,
	) -> Result<(P, (StructuredZxReport, usize))> {
		let Self {
			client,
			seed,
			limits,
		} = self;
		let report = StructuredZxReport::new(source);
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
			let handle = source.handle(block.id).ok_or(Error::InvalidId)?;
			let view = editor.block(handle)?;
			editor.work().charge(block.instructions.len())?;
			edit.block(handle, &view)?;
		}
		let ZxEdit {
			windows,
			proofs,
			mut report,
			..
		} = edit;
		if windows.is_empty() {
			return Ok((source.clone(), (report, editor.work().used)));
		}
		let edited = editor.apply(windows)?;
		if proofs.len() != edited.rewrites.len() {
			return Err(Error::InvalidId.into());
		}
		for ((interface, seed, certificate), rewrite) in proofs.into_iter().zip(edited.rewrites) {
			report.accepted.push(StructuredExactCertificate {
				occurrences: rewrite.inputs,
				interface: interface.into_iter().map(|w| (w.slot, w.index)).collect(),
				seed,
				certificate,
				outputs: rewrite.outputs,
			});
		}
		report.claim = report.claim.changed(
			OptimizerSnapshot::Structured(edited.program.snapshot()),
			PassClaim::ExactReplayed,
		);
		Ok((edited.program, (report, edited.work)))
	}
}
