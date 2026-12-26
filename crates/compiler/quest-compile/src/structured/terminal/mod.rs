//! Transactional terminal fusion for mixed executable regions.
mod fragment;
#[cfg(test)]
pub(super) mod linear;
use super::exact::{self, Context, ResolvedGate, Wire};
use crate::{
	Angle, ApproximationMode, BoundGate, BudgetCategory, BudgetLease, BudgetLedger, Control,
	ControlState, CostProfile, Gate, LanguageError, Program, QuantumRegionBuilder,
	StructuredQuantumError, TargetOptions, TerminalOptions, TerminalStatus, Verified,
};
use quest_language::{
	GateKind,
	classical::ScalarValue,
	semantic::CompileLimits,
	ssa::{self, InstructionKind as K},
};
use std::collections::BTreeMap;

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
	pub inputs: Vec<crate::StructuredOccurrence>,
	pub interface: Vec<ssa::Place>,
	pub capture: usize,
}
fn report_storage(rewrites: &[StructuredFusion], capacity: usize) -> usize {
	let fixed = capacity.saturating_mul(size_of::<StructuredFusion>());
	rewrites.iter().fold(fixed, |total, rewrite| {
		let bytes = total
			.saturating_add(
				rewrite
					.inputs
					.capacity()
					.saturating_mul(size_of::<crate::StructuredOccurrence>()),
			)
			.saturating_add(
				rewrite
					.interface
					.capacity()
					.saturating_mul(size_of::<ssa::Place>()),
			);
		rewrite.interface.iter().fold(bytes, |total, place| {
			total.saturating_add(
				place
					.indices
					.capacity()
					.saturating_mul(size_of::<ssa::ValueId>()),
			)
		})
	})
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
		terminal: TerminalOptions,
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
		match transform(
			&outcome.program,
			terminal,
			options,
			ledger,
			metadata,
			report_bytes,
		) {
			Ok((Some((program, rewrites, publication)), status, fusion)) => {
				outcome.report.claim = outcome.report.claim.changed(
					crate::OptimizerSnapshot::Structured(program.ssa().snapshot()),
					crate::PassClaim::NumericalRounding,
				);
				outcome.program = program;
				outcome.report.windows = rewrites.len();
				outcome.report.rewrites = rewrites;
				outcome.report.status = status;
				outcome.report.fusion = fusion;
				outcome.allowance = publication;
			}
			Ok((None, status, fusion)) => {
				outcome.report.status = status;
				outcome.report.fusion = fusion;
			}
			Err(failure) => {
				let (error, fusion) = *failure;
				outcome.report.fusion = fusion;
				outcome.report.status = error.exhaustion()?;
			}
		}
		Ok(outcome)
	}
}

fn local_program(
	gates: &[ResolvedGate],
	wires: &[(Wire, ssa::Place)],
) -> crate::Result<crate::BoundRegion> {
	let mut builder = QuantumRegionBuilder::new(wires.len(), 0)?;
	for resolved in gates {
		append_local_gate(&mut builder, resolved, wires)?;
	}
	builder.finish()?.bind(&[])
}

#[expect(
	clippy::redundant_pub_crate,
	reason = "Shared adapter must not be reexported by the public glob"
)]
pub(crate) fn append_local_gate(
	builder: &mut QuantumRegionBuilder,
	resolved: &ResolvedGate,
	wires: &[(Wire, ssa::Place)],
) -> crate::Result<()> {
	let local = resolved
		.wires
		.iter()
		.map(|wire| {
			builder.qubit(
				wires
					.iter()
					.position(|(known, _)| known == wire)
					.ok_or(crate::Error::InvalidId)?,
			)
		})
		.collect::<crate::Result<Vec<_>>>()?;
	append_action(
		builder,
		&local,
		resolved.gate,
		resolved.inverse,
		&resolved.controls,
		&resolved.parameters,
	)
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
type TransformResult = std::result::Result<
	(
		Option<Publication>,
		TerminalStatus,
		Option<crate::FusionStatus>,
	),
	Box<(StructuredTerminalError, Option<crate::FusionStatus>)>,
>;
#[expect(
	clippy::too_many_lines,
	reason = "Keep SSA and native-fragment preparation in a single atomic publication transaction"
)]
fn transform(
	source: &Program<Verified>,
	terminal: TerminalOptions,
	options: &TargetOptions,
	ledger: &BudgetLedger,
	metadata: u64,
	report_bytes: usize,
) -> TransformResult {
	let mut fusion: Option<crate::FusionStatus> = None;
	let result: Result<(Option<Publication>, TerminalStatus)> = (|| {
		// SSA, constants, gates and verifier tables. Existing matrix payloads remain
		// borrowed from the input and need no second reservation.
		let mut scratch =
			ledger.reserve(BudgetCategory::Candidate, 0, metadata.saturating_mul(8))?;
		#[allow(clippy::collection_is_never_read)]
		// Keeps RAII BudgetLease tokens alive until return.
		let mut allowances = Vec::new();
		let scan_items = source
			.ssa()
			.blocks()
			.iter()
			.try_fold(0usize, |sum, block| {
				block.instructions.iter().try_fold(sum, |sum, item| {
					let extra = match &item.kind {
						K::Gate {
							arguments,
							operands,
							modifiers,
							..
						} => arguments
							.len()
							.checked_add(operands.len())
							.and_then(|n| n.checked_add(modifiers.len())),
						_ => Some(0),
					}
					.ok_or(crate::Error::WorkLimit)?;
					sum.checked_add(extra)
						.and_then(|n| n.checked_add(1))
						.ok_or(crate::Error::WorkLimit)
				})
			})?;
		ledger.reserve(
			BudgetCategory::Verification,
			count(scan_items.checked_mul(64).ok_or(crate::Error::WorkLimit)?)?,
			0,
		)?;
		let constants = source
			.ssa()
			.blocks()
			.iter()
			.flat_map(|block| &block.instructions)
			.filter_map(|item| match (&item.kind, item.results.as_slice()) {
				(K::Constant(value), [result]) => Some((result.id, *value)),
				(K::Capture { index, .. }, [result]) => source
					.captures()
					.get(*index)
					.map(|value| (result.id, *value)),
				_ => None,
			})
			.collect::<BTreeMap<_, ScalarValue>>();
		let mut raw = source.ssa().clone().into_unverified();
		let compile = CompileLimits {
			storage_bytes: usize::try_from(options.limits().max_bytes())
				.map_err(|_| LanguageError::Budget("terminal storage"))?,
			..CompileLimits::default()
		};
		charge_verification(&raw, ledger)?;
		let mut values = raw.value_allocator(compile).map_err(LanguageError::from)?;
		let mut bank = source.oracle_bank().clone();
		let mut capture = bank.keys().next_back().copied().map_or_else(
			|| Ok(source.captures().len()),
			|last| {
				last.checked_add(1)
					.map(|next| next.max(source.captures().len()))
					.ok_or(LanguageError::Budget("terminal capture"))
			},
		)?;
		let original_blocks = raw.blocks.len();
		let mut rewrites = Vec::new();
		let mut status = TerminalStatus::Complete;
		for block_index in 0..original_blocks {
			let block = raw.blocks.get(block_index).ok_or(crate::Error::InvalidId)?;
			if raw
				.regions
				.get(block.region.index())
				.ok_or(crate::Error::InvalidId)?
				.gate
			{
				continue;
			}
			let mut output = Vec::new();
			let instructions = block.instructions.clone();
			let mut offset = 0usize;
			while offset < instructions.len() {
				let context = Context {
					slots: &raw.slots,
					constants: &constants,
				};
				let first = instructions.get(offset).ok_or(crate::Error::InvalidId)?;
				let Some(first_gate) = exact::gate(first, &context) else {
					output.push(first.clone());
					offset = offset
						.checked_add(1)
						.ok_or(LanguageError::Budget("terminal offset"))?;
					continue;
				};
				let mut gates = vec![first_gate];
				let mut end = offset
					.checked_add(1)
					.ok_or(LanguageError::Budget("terminal offset"))?;
				let mut last_gate = offset;
				while let Some(item) = instructions.get(end) {
					if gates.len() >= 64 {
						break;
					}
					if let Some(gate) = exact::gate(item, &context) {
						gates.push(gate);
						last_gate = end;
					} else if !matches!(item.kind, K::Constant(_)) {
						break;
					}
					end = end
						.checked_add(1)
						.ok_or(LanguageError::Budget("terminal offset"))?;
				}
				let operands = gates.iter().try_fold(0usize, |sum, gate| {
					sum.checked_add(gate.wires.len())
						.ok_or(crate::Error::WorkLimit)
				})?;
				let interface_work = operands
					.checked_mul(operands)
					.and_then(|n| n.checked_add(gates.len().checked_mul(256)?))
					.ok_or(crate::Error::WorkLimit)?;
				let _interface = ledger.reserve(
					BudgetCategory::Candidate,
					count(interface_work)?,
					count(
						operands
							.checked_mul(512)
							.ok_or(LanguageError::Budget("terminal interface storage"))?,
					)?,
				)?;
				let mut wires = Vec::<(Wire, ssa::Place)>::new();
				for gate in &gates {
					for (wire, place) in gate.wires.iter().zip(&gate.places) {
						if !wires.iter().any(|(known, _)| known == wire) {
							wires.push((*wire, place.clone()));
						}
					}
				}
				if gates.len() < 2
					|| wires.is_empty()
					|| wires.len() > options.target().deployment().width()
				{
					output.extend_from_slice(
						instructions
							.get(offset..end)
							.ok_or(crate::Error::InvalidId)?,
					);
					offset = end;
					continue;
				}
				let bound = local_program(&gates, &wires)?;
				let candidate = crate::optimize::TerminalSearch::run_embedded(
					&bound,
					terminal,
					options.target(),
					ledger,
				)?;
				if matches!(fusion, None | Some(crate::FusionStatus::Complete)) {
					fusion = Some(candidate.report.fusion_status());
				}
				status = match candidate.report.status() {
					TerminalStatus::Complete => status,
					other => other,
				};
				let Some((fused, lease)) = candidate.winner.filter(|_| {
					candidate.report.claim().kind() == crate::PassClaim::NumericalRounding
				}) else {
					output.extend_from_slice(
						instructions
							.get(offset..end)
							.ok_or(crate::Error::InvalidId)?,
					);
					offset = end;
					continue;
				};
				let (fragment, kept_lease) =
					fragment::freeze(fused, lease, gates.len(), wires.len(), ledger, &mut scratch)?;
				allowances.push(kept_lease);
				let region = raw
					.append_target_oracle_region(capture, wires.len(), &mut values, compile)
					.map_err(LanguageError::from)?;
				let kind = K::Call {
					region,
					arguments: wires
						.iter()
						.map(|(_, place)| ssa::CallArgument::Reference {
							place: place.clone(),
							mutable: true,
						})
						.collect(),
					controls: vec![],
					modifiers: vec![],
					memory: first.kind.memory().ok_or(crate::Error::InvalidId)?,
				};
				for (position, item) in instructions
					.get(offset..end)
					.ok_or(crate::Error::InvalidId)?
					.iter()
					.enumerate()
				{
					if matches!(item.kind, K::Constant(_)) {
						output.push(item.clone());
					}
					if offset.checked_add(position) == Some(last_gate) {
						output.push(ssa::Instruction {
							results: item.results.clone(),
							effect: kind.effect(),
							accesses: kind.accesses(),
							kind: kind.clone(),
							span: first.span,
						});
					}
				}
				let inputs = instructions
					.get(offset..end)
					.ok_or(crate::Error::InvalidId)?
					.iter()
					.enumerate()
					.filter(|(_, item)| matches!(item.kind, K::Gate { .. }))
					.map(|(position, item)| {
						Ok(crate::StructuredOccurrence {
							block: raw
								.blocks
								.get(block_index)
								.ok_or(crate::Error::InvalidId)?
								.id,
							instruction: offset
								.checked_add(position)
								.ok_or(LanguageError::Budget("terminal source occurrence"))?,
							memory: exact::memory_result(item)?,
							span: item.span,
						})
					})
					.collect::<Result<Vec<_>>>()?;
				rewrites.push(StructuredFusion {
					inputs,
					interface: wires.iter().map(|(_, place)| place.clone()).collect(),
					capture,
				});
				bank.insert(capture, fragment);
				capture = capture
					.checked_add(1)
					.ok_or(LanguageError::Budget("terminal capture"))?;
				offset = end;
			}
			raw.blocks
				.get_mut(block_index)
				.ok_or(crate::Error::InvalidId)?
				.instructions = output;
		}
		drop(constants);
		if rewrites.is_empty() {
			return Ok((None, status));
		}
		charge_verification(&raw, ledger)?;
		let verified = raw.verify_target(compile).map_err(LanguageError::from)?;
		let published = source.clone().publish_oracles(verified, bank)?;
		let publication = ledger.publish_structured(
			&published,
			scratch,
			report_bytes.saturating_add(report_storage(&rewrites, rewrites.capacity())),
			compile.storage_bytes,
		)?;
		Ok((Some((published, rewrites, publication)), status))
	})();
	match result {
		Ok((publication, status)) => Ok((publication, status, fusion)),
		Err(error) => Err(Box::new((error, fusion))),
	}
}

#[expect(
	clippy::redundant_pub_crate,
	reason = "Shared accounting must not be reexported by the public glob"
)]
pub(crate) fn charge_verification(raw: &ssa::Program, ledger: &BudgetLedger) -> Result<()> {
	let nodes = raw.blocks.iter().try_fold(0usize, |sum, block| {
		sum.checked_add(block.instructions.len())
			.ok_or(crate::Error::WorkLimit)
	})?;
	charge_graph(nodes, raw.blocks.len(), ledger)
}

pub(super) fn charge_graph(nodes: usize, blocks: usize, ledger: &BudgetLedger) -> Result<()> {
	let work = nodes
		.checked_mul(nodes)
		.and_then(|n| {
			blocks
				.checked_mul(blocks)
				.and_then(|b| b.checked_mul(blocks))
				.and_then(|b| n.checked_add(b))
		})
		.ok_or(crate::Error::WorkLimit)?;
	ledger.reserve(BudgetCategory::Verification, count(work)?, 0)?;
	Ok(())
}
