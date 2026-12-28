//! Transactional terminal fusion for mixed executable regions.
mod fragment;
#[cfg_attr(
	not(test),
	expect(dead_code, reason = "checked selections await target dispatch")
)]
pub(super) mod selection;
#[cfg(test)]
pub(in crate::structured) mod tests;
use super::edit::{Editor, Replacement, ResolvedGate, StructuredOccurrence, View, Window};
use super::exact::Wire;
use crate::{
	Angle, ApproximationMode, BoundGate, BudgetCategory, BudgetLease, BudgetLedger, Control,
	ControlState, CostProfile, Error, FusionStatus, Gate, LanguageError, OracleFragment, PassClaim,
	Program, QuantumRegionBuilder, StructuredQuantumError, TargetOptions, TerminalStatus, Verified,
};
use quest_language::{
	GateKind,
	classical::ScalarValue,
	semantic::CompileLimits,
	ssa::{self, Block, InstructionKind as K, LinearId, SlotId, VerifiedProgram},
};

#[derive(Debug, thiserror::Error)]
pub enum StructuredTerminalError {
	#[error(transparent)]
	Circuit(#[from] crate::Error),
	#[error(transparent)]
	Language(#[from] LanguageError),
	#[error(transparent)]
	Quantum(#[from] StructuredQuantumError),
}
type Result<T> = std::result::Result<T, StructuredTerminalError>;
impl StructuredTerminalError {
	pub(super) fn exhaustion(self) -> Result<TerminalStatus> {
		use crate::Error;
		let circuit = match &self {
			Self::Circuit(error) | Self::Quantum(StructuredQuantumError::Circuit(error)) => error,
			Self::Language(error) | Self::Quantum(StructuredQuantumError::Language(error)) => {
				match error {
					LanguageError::Circuit(error) => error.as_ref(),
					LanguageError::Budget(_) => return Ok(TerminalStatus::StorageLimit),
					LanguageError::Semantic(error)
						if error.kind == quest_language::semantic::ErrorKind::Resource =>
					{
						let resource = error
							.resource
							.map(|usage| usage.resource)
							.or(error.overflow_resource);
						return Ok(
							if resource
								== Some(quest_language::diagnostic::ResourceKind::OptimizationWork)
							{
								TerminalStatus::WorkLimit
							} else {
								TerminalStatus::StorageLimit
							},
						);
					}
					_ => return Err(self),
				}
			}
		};
		match circuit {
			Error::WorkLimit => Ok(TerminalStatus::WorkLimit),
			Error::StorageLimit | Error::Budget(_) => Ok(TerminalStatus::StorageLimit),
			_ => Err(self),
		}
	}
}
#[derive(Debug, Clone)]
pub struct StructuredTerminalReport {
	claim: crate::ScopedClaim,
	windows: usize,
	rewrites: Vec<StructuredFusion>,
	status: TerminalStatus,
	fusion: Option<crate::FusionStatus>,
}
/// Immediate source occurrences and the fixed ordered oracle interface.
#[derive(Debug, Clone)]
pub struct StructuredFusion {
	pub inputs: Vec<StructuredOccurrence>,
	pub outputs: Vec<LinearId>,
	pub interface: Vec<(SlotId, usize)>,
	pub capture: usize,
}

fn report_storage(rewrites: &[StructuredFusion], capacity: usize) -> usize {
	rewrites.iter().fold(
		capacity.saturating_mul(size_of::<StructuredFusion>()),
		|bytes, r| {
			bytes
				.saturating_add(
					r.inputs
						.capacity()
						.saturating_mul(size_of::<StructuredOccurrence>()),
				)
				.saturating_add(r.outputs.capacity().saturating_mul(size_of::<LinearId>()))
				.saturating_add(
					r.interface
						.capacity()
						.saturating_mul(size_of::<(SlotId, usize)>()),
				)
		},
	)
}

impl StructuredTerminalReport {
	#[must_use]
	pub const fn claim(&self) -> &crate::ScopedClaim {
		&self.claim
	}
	#[must_use]
	pub const fn fused_windows(&self) -> usize {
		self.windows
	}
	#[must_use]
	pub const fn status(&self) -> TerminalStatus {
		self.status
	}
	/// First configured limit reached across the attempted windows, or
	/// completion when all fit. No window attempted returns `None`.
	#[must_use]
	pub const fn fusion_status(&self) -> Option<crate::FusionStatus> {
		self.fusion
	}
	#[must_use]
	pub fn rewrites(&self) -> &[StructuredFusion] {
		&self.rewrites
	}
}
#[derive(Debug)]
pub struct StructuredTerminalOutcome {
	program: Program<Verified>,
	report: StructuredTerminalReport,
	allowance: BudgetLease,
}
impl StructuredTerminalOutcome {
	#[must_use]
	pub const fn program(&self) -> &Program<Verified> {
		&self.program
	}
	#[must_use]
	pub const fn report(&self) -> &StructuredTerminalReport {
		&self.report
	}
	#[must_use]
	pub fn into_program(self) -> Program<Verified> {
		self.program
	}
	pub(super) const fn metadata(&self) -> u64 {
		self.allowance.bytes()
	}
	pub(super) fn into_parts(self) -> (Program<Verified>, StructuredTerminalReport, BudgetLease) {
		(self.program, self.report, self.allowance)
	}
}
fn count(value: usize) -> Result<u64> {
	u64::try_from(value).map_err(|_| LanguageError::Budget("structured terminal count").into())
}
#[expect(
	clippy::redundant_pub_crate,
	reason = "Shared admission must not be reexported by the public glob"
)]
pub(crate) fn validate_target(program: &Program<Verified>, options: &TargetOptions) -> Result<()> {
	let entry = program.ssa().program().entry;
	let width = program
		.ssa()
		.slots()
		.iter()
		.filter(|slot| slot.region == entry)
		.try_fold(0usize, |sum, slot| match slot.ty {
			ssa::Type::Qubit(count) => sum
				.checked_add(count)
				.ok_or(LanguageError::Budget("terminal target width")),
			_ => Ok(sum),
		})?;
	if width != options.target().deployment().width() {
		return Err(crate::Error::Budget("terminal target width").into());
	}
	Ok(())
}
const fn can_fuse(options: &TargetOptions) -> bool {
	matches!(options.target().profile(), CostProfile::NativeV2(_))
		&& !matches!(options.approximation(), ApproximationMode::Global(_))
}
impl Program<Verified> {
	pub(super) fn fuse_terminal_admitted(
		self,
		options: &TargetOptions,
		ledger: &BudgetLedger,
		input: BudgetLease,
		report_bytes: usize,
	) -> Result<StructuredTerminalOutcome> {
		let snapshot = self.ssa().snapshot();
		let metadata = input.bytes();
		let mut outcome = StructuredTerminalOutcome {
			program: self,
			report: StructuredTerminalReport {
				claim: crate::ScopedClaim::unchanged(crate::OptimizerSnapshot::Structured(
					snapshot,
				)),
				windows: 0,
				rewrites: Vec::new(),
				status: TerminalStatus::Complete,
				fusion: None,
			},
			allowance: input,
		};
		if !can_fuse(options) {
			return Ok(outcome);
		}
		let mut search = Search {
			ledger,
			options,
			status: TerminalStatus::Complete,
			fusion: None,
		};
		let result = search.transform(&outcome.program, metadata, report_bytes);
		outcome.report.fusion = search.fusion;
		outcome.report.status = search.status;
		match result {
			Ok(Some((program, rewrites, publication))) => {
				outcome.report.claim = outcome.report.claim.changed(
					crate::OptimizerSnapshot::Structured(program.ssa().snapshot()),
					crate::PassClaim::NumericalRounding,
				);
				outcome.program = program;
				outcome.report.windows = rewrites.len();
				outcome.report.rewrites = rewrites;
				outcome.allowance = publication;
			}
			Ok(None) => (),
			Err(error) => outcome.report.status = error.exhaustion()?,
		}
		Ok(outcome)
	}
}

fn append_action(
	builder: &mut QuantumRegionBuilder,
	local: &[crate::QubitId],
	kind: GateKind,
	inverse: bool,
	signs: &[bool],
	bits: &[u64],
) -> crate::Result<()> {
	let controls = local
		.iter()
		.zip(signs)
		.map(|(&qubit, &positive)| {
			Control::new(
				qubit,
				if positive {
					ControlState::One
				} else {
					ControlState::Zero
				},
			)
		})
		.collect::<Vec<_>>();
	let parameters = bits.iter().copied().map(f64::from_bits).collect::<Vec<_>>();
	if kind == GateKind::GlobalPhase {
		let angle = Angle::radians(*parameters.first().ok_or(crate::Error::InvalidId)?)?;
		builder.global_phase(if inverse { angle.negated()? } else { angle }, &controls)?;
	} else {
		let gate = Gate::from_bound(&BoundGate::from_kind(kind, &parameters)?)?;
		builder.gate(
			if inverse { gate.adjoint()? } else { gate },
			local.get(controls.len()..).ok_or(crate::Error::InvalidId)?,
			&controls,
		)?;
	}
	Ok(())
}

type Publication = (Program<Verified>, Vec<StructuredFusion>, BudgetLease);
#[expect(
	clippy::redundant_pub_crate,
	reason = "Shared accounting must not be reexported by the public glob"
)]
pub(crate) fn charge_verification(raw: &ssa::Program, ledger: &BudgetLedger) -> Result<()> {
	let nodes = raw.blocks.iter().try_fold(0usize, |sum, block| {
		sum.checked_add(block.instructions.len())
			.ok_or(crate::Error::WorkLimit)
	})?;
	charge_graph(nodes, raw.blocks.len(), ledger).map_err(Into::into)
}

pub(super) fn charge_graph(
	nodes: usize,
	blocks: usize,
	ledger: &BudgetLedger,
) -> crate::Result<()> {
	let work = nodes
		.checked_mul(nodes)
		.and_then(|n| {
			blocks
				.checked_mul(blocks)
				.and_then(|b| b.checked_mul(blocks))
				.and_then(|b| n.checked_add(b))
		})
		.ok_or(crate::Error::WorkLimit)?;
	ledger.charge_work(u64::try_from(work).map_err(|_| Error::WorkLimit)?)?;
	Ok(())
}
pub(super) fn append_local_gate(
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
	append_action(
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

fn selections<'a, R, M>(
	block: &'a Block<R, M>,
	view: &'a View<'_, R>,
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
		let ledger = self.ledger;
		self.search(gates, |wires, _, fused, lease| {
			let (body, lease) =
				fragment::freeze(fused, lease, gates.len(), wires.len(), ledger, scratch)?;
			Ok(Proposal { wires, body, lease })
		})
	}

	fn search<T>(
		&mut self,
		gates: &[&ResolvedGate],
		finish: impl FnOnce(
			Vec<Wire>,
			&crate::BoundRegion,
			crate::FusedRegion,
			BudgetLease,
		) -> Result<T>,
	) -> Result<Option<T>> {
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
		finish(wires, &bound, fused, lease).map(Some)
	}

	fn transform(
		&mut self,
		source: &Program<Verified>,
		metadata: u64,
		proof: usize,
	) -> Result<Option<Publication>> {
		let graph = source.ssa();
		let captures = source.captures();
		let mut scratch =
			self.ledger
				.reserve(BudgetCategory::Candidate, 0, metadata.saturating_mul(8))?;
		let work = scan_items(graph)?.checked_mul(64).ok_or(Error::WorkLimit)?;
		self.ledger.charge_work(count(work)?)?;
		let compile = CompileLimits {
			storage_bytes: usize::try_from(scratch.bytes()).map_err(|_| Error::StorageLimit)?,
			..CompileLimits::default()
		};
		let mut editor = Editor::new(graph, captures, compile, work)?;
		let mut capture = source.oracle_bank().keys().next_back().copied().map_or(
			Ok(captures.len()),
			|last| {
				last.checked_add(1)
					.map(|id| id.max(captures.len()))
					.ok_or(LanguageError::Budget("terminal capture"))
			},
		)?;
		let mut bank = source.oracle_bank().clone();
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
			.map(|(edit, (capture, interface))| StructuredFusion {
				inputs: edit.inputs,
				outputs: edit.outputs,
				interface,
				capture,
			})
			.collect::<Vec<_>>();
		let bytes = proof.saturating_add(report_storage(&rewrites, rewrites.capacity()));
		let published = source.clone().publish_oracles(edited.program, bank)?;
		let publication =
			self.ledger
				.publish_structured(&published, scratch, bytes, compile.storage_bytes)?;
		drop(fragments);
		Ok(Some((published, rewrites, publication)))
	}
}

pub(super) fn scan_items(graph: &VerifiedProgram) -> Result<usize> {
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
