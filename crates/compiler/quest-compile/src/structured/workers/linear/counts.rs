//! Count uses of the certified replacements. Stored definitions and
//! prepared lanes do not determine how often a call runs.
use super::super::{StructuredRotationCertificate, synthesis::RotationCounter};
use crate::structured::exact::Budget;
use quest_language::{
	GateKind as G,
	ssa::{
		Block, BlockId, CoherentOperation as Op, GateModifier, Instruction, InstructionKind as K,
		LinearType, Program, Repetition, RoutineBody, RoutineId, RoutineProgram,
		VerifiedRoutineProgram,
	},
	vm::{InterpreterLimits, RunInputs, direct},
};
use std::collections::BTreeMap;

enum Call {
	ControlFlow(BlockId, usize),
	Count(usize),
}

struct Paths<'a, R, M> {
	blocks: &'a [Block<R, M>],
	counts: BTreeMap<BlockId, Option<usize>>,
	branch: bool,
}

impl<'a, R: Copy, M> Paths<'a, R, M> {
	const fn new(blocks: &'a [Block<R, M>]) -> Self {
		Self {
			blocks,
			counts: BTreeMap::new(),
			branch: false,
		}
	}
	fn visit(
		&mut self,
		id: BlockId,
		depth: usize,
		call: &mut impl FnMut(R, &M, &Instruction<R, M>) -> Option<Call>,
	) -> Option<usize> {
		if depth > 256 {
			return None;
		}
		if let Some(count) = self.counts.get(&id) {
			return *count;
		}
		// Revisiting an incomplete block is a cycle.
		self.counts.insert(id, None);
		let block = self.blocks.get(id.index())?;
		let mut total = 0usize;
		let next = depth.checked_add(1)?;
		for item in &block.instructions {
			let n = match &item.kind {
				K::Measure | K::Reset | K::Payload { .. } => return None,
				// Explicit synthesis rejects every unresolved CFG rotation.
				K::Gate {
					gate: G::Rx | G::Ry | G::Rz,
					..
				} => 1,
				K::Call {
					region, modifiers, ..
				} => match call(*region, modifiers, item)? {
					Call::ControlFlow(entry, repeats) => {
						self.visit(entry, next, call)?.checked_mul(repeats)?
					}
					Call::Count(n) => n,
				},
				_ => continue,
			};
			total = total.checked_add(n)?;
		}
		let mut longest = 0;
		let edges = block.terminator.as_ref()?.edges();
		self.branch |= edges.len() > 1;
		for edge in edges {
			longest = longest.max(self.visit(edge.target, next, call)?);
		}
		let count = total.checked_add(longest)?;
		self.counts.insert(id, Some(count));
		Some(count)
	}
}

pub(super) fn path_count(program: &Program) -> Option<usize> {
	let entry = program.regions.get(program.entry.index())?.entry;
	Paths::new(&program.blocks).visit(entry, 0, &mut |region, modifiers, item| {
		let callee = program.regions.get(region.index())?;
		if callee.oracle.is_some()
			|| modifiers
				.iter()
				.any(|m| matches!(m, GateModifier::Power(_)))
		{
			return None;
		}
		let lanes = if callee.gate {
			broadcast_lanes(item)?
		} else {
			1
		};
		Some(Call::ControlFlow(callee.entry, lanes))
	})
}

// One immutable owner, no angle or wire cache. The number of visits to a
// straight-line definition is independent of the sign and binding at its use.
struct Bodies<'a> {
	table: &'a RoutineProgram,
	proofs: &'a [StructuredRotationCertificate],
	counts: BTreeMap<RoutineId, usize>,
}

impl Bodies<'_> {
	fn visit(&mut self, id: RoutineId) -> Option<usize> {
		if let Some(&count) = self.counts.get(&id) {
			return Some(count);
		}
		let RoutineBody::Coherent(body) = &self.table.routine(id)?.body else {
			return None;
		};
		// Only source-backed gates with static, single-use operands are
		// editable. Count their actual certificates, even under opaque parents.
		let mut total = self
			.proofs
			.iter()
			.filter(|r| Some(r.occurrence.block) == body.bindings)
			.count();
		for item in &body.instructions {
			let times = item.modifiers.repeat.get();
			if times == 0 {
				continue;
			}
			let count = match &item.operation {
				Op::Gate { .. } | Op::Fence => continue,
				Op::Matrix { .. } => return None,
				Op::Call(call) => self.visit(call.routine)?,
				Op::Conjugation { outside, middle } => self
					.visit(outside.routine)?
					.checked_mul(2)?
					.checked_add(self.visit(middle.routine)?)?,
				// Both signed calls execute. Only CFG successors are exclusive.
				Op::Select { zero, one, .. } => self
					.visit(zero.routine)?
					.checked_add(self.visit(one.routine)?)?,
			};
			total = total.checked_add(count.checked_mul(times)?)?;
		}
		self.counts.insert(id, total);
		Some(total)
	}
}

fn trace(source: &VerifiedRoutineProgram, work: &mut Budget) -> Option<usize> {
	let steps = work.limit.checked_sub(work.used)?.min(1_000_000);
	let mut backend = RotationCounter::default();
	let result = direct::run(
		source.runnable()?,
		&mut backend,
		&RunInputs::default(),
		InterpreterLimits {
			steps,
			call_frames: 64,
			storage_bytes: 64 * 1024 * 1024,
		},
	);
	// Refused traces have no step receipt and spend their full allowance.
	work.charge(result.as_ref().map_or(steps, |output| output.steps))
		.ok()?;
	result.ok().map(|_| backend.rotations)
}

pub(in crate::structured::workers) fn executions(
	source: &VerifiedRoutineProgram,
	edited: &VerifiedRoutineProgram,
	proofs: &[StructuredRotationCertificate],
	work: &mut Budget,
) -> Option<usize> {
	if source.requirements().matrix() || source.requirements().channel() {
		return None;
	}
	let table = source.program();
	let RoutineBody::ControlFlow { entry } = table.routine(table.entry)?.body else {
		return None;
	};
	let mut paths = Paths::new(&table.blocks);
	let mut bodies = Bodies {
		table,
		proofs,
		counts: BTreeMap::new(),
	};
	let bound = paths.visit(entry, 0, &mut |region, modifiers, item| {
		let Repetition::Fixed(times) = modifiers.repeat else {
			return None;
		};
		let repeat = times.get();
		if repeat == 0 {
			return Some(Call::Count(0));
		}
		match table.routine(region)?.body {
			// Procedure registers are whole arguments for each call.
			RoutineBody::ControlFlow { entry } => Some(Call::ControlFlow(entry, repeat)),
			RoutineBody::Coherent(_) => Some(Call::Count(
				bodies
					.visit(region)?
					.checked_mul(repeat)?
					.checked_mul(broadcast_lanes(item)?)?,
			)),
		}
	});
	if !paths.branch && bound.is_some() {
		return bound;
	}
	// A deterministic trace can resolve a loop or tighten a branch bound.
	// Every CFG rotation was certified and lowering emits no rotations.
	// Subtract untouched opaque rotations along the same observation-free
	// path only if a coherent definition still contains one.
	let Some(before) = trace(source, work) else {
		return bound;
	};
	let untouched = edited.program().routines.iter().any(|row| {
		let RoutineBody::Coherent(body) = &row.body else {
			return false;
		};
		body.instructions.iter().any(|item| {
			matches!(
				item.operation,
				Op::Gate {
					gate: G::Rx | G::Ry | G::Rz,
					..
				}
			)
		})
	});
	if untouched {
		trace(edited, work)
			.and_then(|remaining| before.checked_sub(remaining))
			.or(bound)
	} else {
		Some(before)
	}
}

// Verified gate calls return one value per operand, including external
// controls. All non-scalar widths must agree, so they describe one broadcast.
fn broadcast_lanes<R, M>(call: &Instruction<R, M>) -> Option<usize> {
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
