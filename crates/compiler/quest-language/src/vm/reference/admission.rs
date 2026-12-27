//! Check the declared interface before starting the reference interpreter.
use super::{
	Fault, QuantumBackend, RunInputs, RuntimeCause, RuntimeContext, VmResult, ssa,
	storage::classical_matches,
};
use crate::semantic::draft;

pub(super) fn inputs<E>(program: &draft::Program, inputs: &RunInputs) -> VmResult<(), E> {
	let declared = program
		.slots
		.iter()
		.filter(|slot| slot.interface == ssa::Interface::Input);
	let mut count = 0usize;
	for slot in declared.clone() {
		count = count.saturating_add(1);
		let cause = match inputs.get(&slot.name) {
			None => RuntimeCause::MissingInput(slot.name.clone()),
			Some(value) if !classical_matches(value, &slot.ty) => {
				RuntimeCause::InputType(slot.name.clone())
			}
			Some(_) => continue,
		};
		// Only the rejection path needs to find the declaration's source occurrence.
		let mut error = Fault::bare(cause);
		for block in &program.blocks {
			let mut instructions = block.instructions.iter().enumerate();
			let declaration = instructions.find(|(_, instruction)| {
				matches!(
					instruction.kind,
					draft::InstructionKind::Input { slot: id, .. } if id == slot.id
				)
			});
			let Some((index, instruction)) = declaration else {
				continue;
			};
			error.block = Some(block.id);
			error.instruction = Some(index);
			error.span = instruction.span;
			error.context.push(RuntimeContext {
				region: block.region,
				block: block.id,
			});
			break;
		}
		return Err(error);
	}
	if inputs.iter().count() > count
		&& let Some((name, _)) = inputs
			.iter()
			.find(|(name, _)| !declared.clone().any(|slot| slot.name == *name))
	{
		return Err(Fault::bare(RuntimeCause::UnexpectedInput(name.to_owned())));
	}
	Ok(())
}

// Walk both arms and reachable callees from the entry. The reference input
// has no verifier summary. Missing payload support takes precedence over a
// missing oracle handler, independent of the order in which we visit blocks.
pub(super) fn handlers<B: QuantumBackend>(program: &draft::Program) -> VmResult<(), B::Error> {
	let summary = reachable(program)?;
	if !summary.payloads.is_empty() && B::PAYLOAD.is_none() {
		return Err(Fault::bare(RuntimeCause::Unsupported(
			"quantum payload execution",
		)));
	}
	if !summary.oracles.is_empty() && B::ORACLE.is_none() {
		return Err(Fault::bare(RuntimeCause::Unsupported("oracle execution")));
	}
	Ok(())
}
#[derive(Default)]
pub(super) struct Reachable {
	pub payloads: std::collections::BTreeSet<usize>,
	pub oracles: std::collections::BTreeSet<usize>,
	pub reset: bool,
}
pub(super) fn reachable<E>(program: &draft::Program) -> VmResult<Reachable, E> {
	use crate::semantic::draft::InstructionKind as K;
	let region = |id: ssa::RegionId| {
		program
			.regions
			.get(id.index())
			.ok_or_else(|| Fault::bare(RuntimeCause::InvalidVerifiedProgram("missing region")))
	};
	let mut pending = vec![region(program.entry)?.entry];
	let mut visited = std::collections::BTreeSet::new();
	let mut summary = Reachable::default();
	while let Some(id) = pending.pop() {
		if !visited.insert(id) {
			continue;
		}
		let block = program
			.blocks
			.get(id.index())
			.ok_or_else(|| Fault::bare(RuntimeCause::InvalidVerifiedProgram("missing block")))?;
		if let Some(id) = &region(block.region)?.oracle {
			summary.oracles.insert(id.index());
		}
		for item in &block.instructions {
			match item.kind {
				K::Call { region: callee, .. } => {
					pending.push(region(callee)?.entry);
				}
				K::Payload { capture, .. } => {
					summary.payloads.insert(capture);
				}
				K::Reset { .. } => summary.reset = true,
				_ => {}
			}
		}
		if let Some(term) = &block.terminator {
			pending.extend(term.edges().iter().map(|edge| edge.target));
		}
	}
	Ok(summary)
}
