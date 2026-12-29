//! Turn source signatures into declarations in the caller's namespace.
//! Keep diagnostic block numbers intact until gate selection has recorded them.
use super::{Binding, Callee, CompileLimits, SemanticError, draft, reserve, sum};
use crate::{
	SourceId,
	routine::link::{self, Import, Linked},
	semantic::{linear, retained::Heap as _, validate::GateDecisions},
	ssa::{Captures, Place, RegionId, RoutineId, SlotId},
};

type Result<T> = std::result::Result<T, SemanticError>;

impl Binding<'_> {
	pub(in crate::semantic) fn link(self, sources: &[SourceId]) -> Result<Linked> {
		let source = &self.template.source;
		let mut limits = self.template.limits;
		reserve(
			&mut limits,
			sum([size_of_val(self.handles), size_of_val(self.captures)])?,
		)?;
		// Admit the clone while the immutable cached draft stays live.
		let mut scratch = self.remaining;
		reserve(&mut scratch, source.program.heap()?)?;
		publish(
			source.program.clone(),
			&source.gates,
			self.captures,
			self.imports(),
			super::source_ids(&self.template.syntax, sources),
			self.remaining,
			limits,
		)
	}
}

pub(super) trait Target {
	fn import(&self, id: RoutineId) -> Import<'_>;
}

impl Target for Callee {
	fn import(&self, id: RoutineId) -> Import<'_> {
		match self {
			Self::Unitary(handle) => Import::new(id, handle),
			Self::Numerical(handle) => Import::new(id, handle),
		}
		.angles_first()
	}
}

impl Target for super::Declaration {
	fn import(&self, id: RoutineId) -> Import<'_> {
		match self {
			Self::Gate(gate) => gate.import(id),
			Self::Procedure(handle) => Import::new(id, handle),
		}
	}
}

pub(super) fn publish<'a, T: Target + 'a>(
	program: draft::Program,
	gates: &GateDecisions,
	captures: &Captures,
	declarations: impl ExactSizeIterator<Item = (RegionId, &'a T)>,
	sources: impl Iterator<Item = SourceId>,
	mut remaining: CompileLimits,
	mut limits: CompileLimits,
) -> Result<Linked> {
	let count = declarations.len();
	limits.nodes = remaining.nodes;
	if count == 0 {
		let caller = linear::routines::lower(program, gates, &[], remaining)?;
		return Ok(Linked::local(
			caller.verify_with_captures(captures.clone(), limits)?,
		));
	}
	let storage = bytes::<Import>(count)?;
	reserve(&mut remaining, storage)?;
	let mut projection = remaining;
	reserve(&mut projection, program.heap()?)?;
	let (program, imports) = project(program, declarations, projection)?;
	let caller = linear::routines::lower(program, gates, &imports, remaining)?;
	// Projection and promotion scratch have gone away. The linker
	// counts the candidate, imports and shared captures together.
	reserve(&mut limits, storage)?;
	link::with_sources(&caller, captures, &imports, sources, limits)
}

fn bytes<T>(count: usize) -> Result<usize> {
	count
		.checked_mul(size_of::<T>())
		.ok_or_else(|| SemanticError::budget("source import storage"))
}

pub(super) fn project<'a, T: Target + 'a>(
	mut program: draft::Program,
	declarations: impl ExactSizeIterator<Item = (RegionId, &'a T)>,
	mut limits: CompileLimits,
) -> Result<(draft::Program, Vec<Import<'a>>)> {
	reserve(
		&mut limits,
		sum([
			bytes::<RegionId>(program.regions.len())?,
			bytes::<Option<SlotId>>(program.slots.len())?,
		])?,
	)?;
	let count = declarations.len();
	let owner = program.id;
	let locals = program
		.regions
		.len()
		.checked_sub(count)
		.ok_or_else(|| SemanticError::invalid("missing routine declaration"))?;
	let mut imports = Vec::with_capacity(count);
	let mut regions = Vec::with_capacity(program.regions.len());
	let mut declarations = declarations.peekable();
	let mut slots = Vec::with_capacity(program.slots.len());
	let mut local = 0;
	for row in &program.regions {
		let index = if let Some((_, handle)) = declarations.next_if(|(id, _)| *id == row.id) {
			let index = sum([locals, imports.len()])?;
			let id = RoutineId::new(owner, index);
			imports.push(handle.import(id));
			index
		} else {
			let index = local;
			local = sum([local, 1])?;
			index
		};
		regions.push(RegionId::new(owner, index));
	}
	if imports.len() != count {
		return Err(SemanticError::invalid("missing source import"));
	}
	let region = |id: RegionId| {
		regions
			.get(id.index())
			.copied()
			.ok_or_else(|| SemanticError::invalid("unknown source region"))
	};
	program.entry = region(program.entry)?;
	let mut next_slot = 0;
	for slot in &mut program.slots {
		slot.region = region(slot.region)?;
		if slot.region.index() < locals {
			slot.id = SlotId::new(owner, next_slot);
			next_slot = sum([next_slot, 1])?;
			slots.push(Some(slot.id));
		} else {
			slots.push(None);
		}
	}
	program.slots.retain(|slot| slot.region.index() < locals);
	let slot = |id: SlotId| {
		slots
			.get(id.index())
			.copied()
			.flatten()
			.ok_or_else(|| SemanticError::invalid("use of a declaration's private slot"))
	};
	for row in &mut program.regions {
		row.id = region(row.id)?;
		if row.id.index() < locals {
			for parameter in &mut row.parameters {
				*parameter = slot(*parameter)?;
			}
		}
	}
	program.regions.retain(|row| row.id.index() < locals);
	// Leave the old blocks indexed until cfg::prune walks the real roots.
	// Declaration blocks now have owners outside the local table.
	for block in &mut program.blocks {
		block.region = region(block.region)?;
		for item in &mut block.instructions {
			rename(&mut item.kind, region, slot)?;
		}
	}
	Ok((program, imports))
}

fn rename(
	instruction: &mut draft::InstructionKind,
	region: impl Fn(RegionId) -> Result<RegionId>,
	slot: impl Fn(SlotId) -> Result<SlotId>,
) -> Result<()> {
	use draft::InstructionKind as K;
	let place = |place: &mut Place| -> Result<()> {
		place.slot = slot(place.slot)?;
		Ok(())
	};
	match instruction {
		K::Input { slot: id, .. }
		| K::Allocate { slot: id, .. }
		| K::AllocateArray { slot: id, .. } => *id = slot(*id)?,
		K::Load { place: p, .. }
		| K::Store { place: p, .. }
		| K::Measure { place: p, .. }
		| K::Reset { place: p, .. } => place(p)?,
		K::Call {
			region: id,
			arguments,
			controls,
			..
		} => {
			*id = region(*id)?;
			for argument in arguments {
				if let draft::CallArgument::Reference { place: p, .. } = argument {
					place(p)?;
				}
			}
			controls.iter_mut().try_for_each(place)?;
		}
		K::Gate { operands, .. }
		| K::Payload {
			places: operands, ..
		}
		| K::Barrier {
			places: operands, ..
		} => operands.iter_mut().try_for_each(place)?,
		K::Constant(_)
		| K::Unary { .. }
		| K::Binary { .. }
		| K::Cast { .. }
		| K::GateParameter { .. }
		| K::Array { .. }
		| K::Builtin { .. }
		| K::Index { .. }
		| K::Capture { .. }
		| K::RangeAdvance { .. }
		| K::Assert { .. } => {}
	}
	Ok(())
}
