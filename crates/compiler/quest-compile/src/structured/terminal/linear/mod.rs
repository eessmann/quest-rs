//! Select on the original verified blocks. Freeze all winning fragments
//! before editing, and keep their matrix leases until the bank is published.
#[cfg(test)]
mod tests;

use super::{Result, Wire, charge_graph, count, fragment};
use crate::{
	BudgetCategory, BudgetLease, BudgetLedger, Error, FusionStatus, LanguageError,
	OptimizerSnapshot, OracleFragment, PassClaim, QuantumRegionBuilder, ScopedClaim, TargetOptions,
	TerminalStatus,
	structured::edit::{Editor, Occurrence, Replacement, ResolvedGate, View, Window},
};
use quest_language::{
	classical::ScalarValue,
	semantic::CompileLimits,
	ssa::{
		SlotId,
		linear::{Block, InstructionKind as K, LinearId, VerifiedProgram},
	},
};
use std::collections::BTreeMap;

type Bank = BTreeMap<usize, OracleFragment>;

pub struct Fusion {
	pub inputs: Vec<Occurrence>,
	pub outputs: Vec<LinearId>,
	pub interface: Vec<(SlotId, usize)>,
	pub capture: usize,
}

pub struct Report {
	pub claim: ScopedClaim,
	pub rewrites: Vec<Fusion>,
	pub status: TerminalStatus,
	pub fusion: Option<FusionStatus>,
}

fn report_storage(rewrites: &[Fusion], capacity: usize) -> usize {
	rewrites
		.iter()
		.fold(capacity.saturating_mul(size_of::<Fusion>()), |bytes, r| {
			bytes
				.saturating_add(r.inputs.capacity().saturating_mul(size_of::<Occurrence>()))
				.saturating_add(r.outputs.capacity().saturating_mul(size_of::<LinearId>()))
				.saturating_add(
					r.interface
						.capacity()
						.saturating_mul(size_of::<(SlotId, usize)>()),
				)
		})
}

// During staging only the graph and bank are published. The compiler's
// outer publisher also owns source metadata, captures and provenance.
pub struct Graph {
	pub program: VerifiedProgram,
	pub bank: Bank,
	pub lease: BudgetLease,
}

impl Graph {
	pub fn admit(program: VerifiedProgram, bank: Bank, ledger: &BudgetLedger) -> Result<Self> {
		Self::publish(
			program,
			bank,
			ledger.reserve(BudgetCategory::Candidate, 0, 0)?,
			0,
			ledger,
		)
	}

	pub fn publish(
		program: VerifiedProgram,
		bank: Bank,
		storage: BudgetLease,
		proof: usize,
		ledger: &BudgetLedger,
	) -> Result<Self> {
		for region in program.regions() {
			if let Some(id) = &region.oracle
				&& bank.get(&id.index()).map(OracleFragment::num_qubits)
					!= Some(region.parameters.len())
			{
				return Err(Error::InvalidId.into());
			}
		}
		let bytes = program
			.retained_bytes()
			.map_err(LanguageError::from)?
			.saturating_add(size_of::<Bank>())
			.saturating_add(bank.len().saturating_mul(
				const { 3 * size_of::<(usize, OracleFragment)>() + size_of::<[usize; 8]>() },
			))
			.saturating_add(proof);
		let (scratch, work) = bank.values().fold((0usize, 1usize), |(bytes, work), body| {
			(
				bytes.saturating_add(body.storage_walk_bytes()),
				work.saturating_add(body.storage_walk_work()),
			)
		});
		let lease = ledger.publish_program(scratch, work, storage, |walk| {
			bank.values().try_fold(bytes, |n, body| {
				n.checked_add(walk.oracle(body)?).ok_or(Error::StorageLimit)
			})
		})?;
		Ok(Self {
			program,
			bank,
			lease,
		})
	}

	pub fn fuse(
		self,
		captures: &[ScalarValue],
		options: &TargetOptions,
		ledger: &BudgetLedger,
		proof: usize,
	) -> Result<(Self, Report)> {
		let claim = ScopedClaim::unchanged(OptimizerSnapshot::Structured(self.program.snapshot()));
		let mut report = Report {
			claim,
			rewrites: Vec::new(),
			status: TerminalStatus::Complete,
			fusion: None,
		};
		if !super::can_fuse(options) {
			return Ok((self, report));
		}
		let mut search = Search {
			ledger,
			options,
			status: TerminalStatus::Complete,
			fusion: None,
		};
		let candidate = search.transform(&self, captures, proof);
		report.fusion = search.fusion;
		report.status = search.status;
		match candidate {
			Ok(Some((graph, rewrites))) => {
				report.claim = claim.changed(
					OptimizerSnapshot::Structured(graph.program.snapshot()),
					PassClaim::NumericalRounding,
				);
				report.rewrites = rewrites;
				Ok((graph, report))
			}
			Ok(None) => Ok((self, report)),
			Err(error) => {
				report.status = error.exhaustion()?;
				Ok((self, report))
			}
		}
	}
}

pub fn append_local_gate(
	builder: &mut QuantumRegionBuilder,
	gate: &ResolvedGate,
	wires: &[Wire],
) -> crate::Result<()> {
	let local = gate
		.wires
		.iter()
		.map(|wire| {
			builder.qubit(
				wires
					.iter()
					.position(|w| w == wire)
					.ok_or(Error::InvalidId)?,
			)
		})
		.collect::<crate::Result<Vec<_>>>()?;
	super::append_action(
		builder,
		&local,
		gate.gate,
		gate.inverse,
		&gate.controls,
		&gate.parameters,
	)
}

struct Search<'a> {
	ledger: &'a BudgetLedger,
	options: &'a TargetOptions,
	status: TerminalStatus,
	fusion: Option<FusionStatus>,
}

struct Proposal {
	wires: Vec<Wire>,
	body: OracleFragment,
	lease: BudgetLease,
}

fn selections<'a>(
	block: &'a Block,
	view: &'a View<'_>,
) -> impl Iterator<Item = (Vec<usize>, Vec<&'a ResolvedGate>)> {
	let mut input = block.instructions.iter().enumerate().peekable();
	// Independent checked groups can overlap. No synthetic call may
	// run until all held registers have been restored.
	let mut held = 0usize;
	std::iter::from_fn(move || {
		while let Some((index, item)) = input.next() {
			match item.kind {
				K::CheckedTake { .. } => held = held.saturating_add(1),
				K::PutHeld => held = held.saturating_sub(1),
				_ => (),
			}
			if held != 0 {
				continue;
			}
			let Some(first) = view.gate(index) else {
				continue;
			};
			let mut gates = vec![first];
			let mut positions = vec![index];
			while gates.len() < 64
				&& let Some(&(offset, op)) = input.peek()
			{
				if let Some(gate) = view.gate(offset) {
					gates.push(gate);
					positions.push(offset);
				} else if !matches!(op.kind, K::Constant(_) | K::Take { .. } | K::Put) {
					break;
				}
				input.next();
			}

			return Some((positions, gates));
		}
		None
	})
}

impl Search<'_> {
	fn propose(
		&mut self,
		gates: &[&ResolvedGate],
		scratch: &mut BudgetLease,
	) -> Result<Option<Proposal>> {
		let operands = gates.iter().try_fold(0usize, |sum, gate| {
			sum.checked_add(gate.wires.len()).ok_or(Error::WorkLimit)
		})?;
		let work = operands
			.checked_mul(operands)
			.and_then(|n| n.checked_add(gates.len().checked_mul(256)?))
			.ok_or(Error::WorkLimit)?;
		let _interface = self.ledger.reserve(
			BudgetCategory::Candidate,
			count(work)?,
			count(operands.saturating_mul(512))?,
		)?;
		let mut wires = Vec::new();
		for gate in gates {
			for &wire in &gate.wires {
				if !wires.contains(&wire) {
					wires.push(wire);
				}
			}
		}
		if gates.len() < 2
			|| wires.is_empty()
			|| wires.len() > self.options.target().deployment().width()
		{
			return Ok(None);
		}
		let mut builder = QuantumRegionBuilder::new(wires.len(), 0)?;
		for gate in gates {
			append_local_gate(&mut builder, gate, &wires)?;
		}
		let bound = builder.finish()?.bind(&[])?;
		let candidate = crate::optimize::TerminalSearch::run_embedded(
			&bound,
			self.options.terminal(),
			self.options.target(),
			self.ledger,
		)?;
		if matches!(self.fusion, None | Some(FusionStatus::Complete)) {
			self.fusion = Some(candidate.report.fusion_status());
		}
		if candidate.report.status() != TerminalStatus::Complete {
			self.status = candidate.report.status();
		}
		let Some((fused, lease)) = candidate
			.winner
			.filter(|_| candidate.report.claim().kind() == PassClaim::NumericalRounding)
		else {
			return Ok(None);
		};
		let (body, lease) =
			fragment::freeze(fused, lease, gates.len(), wires.len(), self.ledger, scratch)?;
		Ok(Some(Proposal { wires, body, lease }))
	}

	fn transform(
		&mut self,
		source: &Graph,
		captures: &[ScalarValue],
		proof: usize,
	) -> Result<Option<(Graph, Vec<Fusion>)>> {
		let graph = &source.program;
		let mut scratch = self.ledger.reserve(
			BudgetCategory::Candidate,
			0,
			source.lease.bytes().saturating_mul(8),
		)?;
		let work = scan_items(graph)?.checked_mul(64).ok_or(Error::WorkLimit)?;
		self.ledger.charge_work(count(work)?)?;
		let compile = CompileLimits {
			storage_bytes: usize::try_from(scratch.bytes()).map_err(|_| Error::StorageLimit)?,
			..CompileLimits::default()
		};
		let mut editor = Editor::new(graph, captures, compile, work)?;
		let mut capture =
			source
				.bank
				.keys()
				.next_back()
				.copied()
				.map_or(Ok(captures.len()), |last| {
					last.checked_add(1)
						.map(|id| id.max(captures.len()))
						.ok_or(LanguageError::Budget("terminal capture"))
				})?;
		let mut bank = source.bank.clone();
		let mut windows = Vec::new();
		let mut fragments = Vec::new();
		let mut interfaces = Vec::new();
		for block in graph.blocks() {
			if graph
				.regions()
				.get(block.region.index())
				.ok_or(Error::InvalidId)?
				.gate
			{
				continue;
			}
			let handle = graph.block_handle(block.id).ok_or(Error::InvalidId)?;
			let view = editor.block(handle)?;
			for (positions, gates) in selections(block, &view) {
				let Some(proposal) = self.propose(&gates, &mut scratch)? else {
					continue;
				};
				bank.insert(capture, proposal.body);
				fragments.push(proposal.lease);
				interfaces.push((
					capture,
					proposal.wires.iter().map(|w| (w.slot, w.index)).collect(),
				));
				windows.push(Window {
					block: handle,
					positions,
					interface: Some(proposal.wires),
					replacement: Replacement::Oracle(capture),
				});
				capture = capture
					.checked_add(1)
					.ok_or(LanguageError::Budget("terminal capture"))?;
			}
		}
		drop(editor);
		if windows.is_empty() {
			return Ok(None);
		}
		let edited = apply(graph, windows, captures, self.ledger, &mut scratch)?;
		let rewrites = edited
			.rewrites
			.into_iter()
			.zip(interfaces)
			.map(|(edit, (capture, interface))| Fusion {
				inputs: edit.inputs,
				outputs: edit.outputs,
				interface,
				capture,
			})
			.collect::<Vec<_>>();
		let bytes = proof.saturating_add(report_storage(&rewrites, rewrites.capacity()));
		let published = Graph::publish(edited.program, bank, scratch, bytes, self.ledger)?;
		drop(fragments);
		Ok(Some((published, rewrites)))
	}
}

pub fn scan_items(graph: &VerifiedProgram) -> Result<usize> {
	let mut count = graph.slots().len();
	for block in graph.blocks() {
		count = count.saturating_add(block.linear_arguments.len());
		for op in &block.instructions {
			let nested = match &op.kind {
				K::Gate {
					arguments,
					modifiers,
					..
				} => arguments.len().saturating_add(modifiers.len()),
				K::Call {
					arguments,
					modifiers,
					..
				} => arguments.len().saturating_add(modifiers.len()),
				K::CheckedTake { checks } => checks.len(),
				_ => 0,
			};
			count = count
				.checked_add(1)
				.and_then(|n| n.checked_add(op.linear_operands.len()))
				.and_then(|n| n.checked_add(nested))
				.ok_or(Error::WorkLimit)?;
		}
	}
	Ok(count)
}

fn apply(
	graph: &VerifiedProgram,
	windows: Vec<Window>,
	captures: &[ScalarValue],
	ledger: &BudgetLedger,
	scratch: &mut BudgetLease,
) -> Result<crate::structured::edit::Edited> {
	// Both verification walks and the writer are bounded before editing.
	let mut nodes = 0usize;
	let mut added = 0usize;
	let mut plans = windows.iter().peekable();
	for block in graph.blocks() {
		let mut open = 0usize;
		nodes = nodes
			.checked_add(block.instructions.len())
			.ok_or(Error::WorkLimit)?;
		for (index, op) in block.instructions.iter().enumerate() {
			match op.kind {
				K::Take { .. } => open = open.saturating_add(1),
				K::Put => open = open.saturating_sub(1),
				_ => (),
			}
			if let Some(plan) =
				plans.next_if(|w| w.block.id() == block.id && w.positions.last() == Some(&index))
			{
				// Temporarily close every open tuple, take the call operands,
				// emit one call, then undo the administrative operations.
				let width = plan.interface.as_ref().ok_or(Error::InvalidId)?.len();
				added = added
					.saturating_add(1)
					.saturating_add(open.saturating_add(width).saturating_mul(2));
			}
		}
	}
	charge_graph(nodes, graph.blocks().len(), ledger)?;
	charge_graph(
		nodes.saturating_add(added),
		graph.blocks().len().saturating_add(windows.len()),
		ledger,
	)?;
	let storage_bytes = graph
		.retained_bytes()
		.map_err(LanguageError::from)?
		.saturating_mul(16)
		.saturating_add(added.saturating_mul(4096));
	ledger.extend(scratch, count(storage_bytes)?)?;
	let (work, allowance) = ledger.pass_work(usize::MAX)?;
	let limits = CompileLimits {
		storage_bytes,
		..CompileLimits::default()
	};
	let edited = Editor::new(graph, captures, limits, work)?.apply(windows)?;
	allowance.commit(count(edited.work)?)?;
	Ok(edited)
}
