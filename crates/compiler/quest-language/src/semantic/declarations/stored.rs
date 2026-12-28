//! Re-derive the caller's obligations on the unpruned draft. Only the
//! separate SSA verifier owns publication. Nothing projected here can run.
use super::{
	Arc, Callee, Declaration, ScalarSite, SemanticError as Error, admit_syntax, compact, compile,
	decision_bytes, resolve, syntax,
};
use crate::{
	classical::{FloatWidth, ScalarType},
	routine::link::{Import, Linked},
	semantic::{linear, retained::Heap as _, template::ScalarSlots, validate},
	ssa::{
		RoutineKind,
		storage::{Budget, bytes},
	},
};

type Result<T> = std::result::Result<T, Error>;

pub(in crate::semantic) struct Caller {
	pub syntax_bytes: usize,
	pub scalars: ScalarSlots,
}

pub(in crate::semantic) fn check(
	syntax: &syntax::Module,
	linked: &Linked,
	width: Option<usize>,
	budget: &mut Budget,
) -> Result<Caller> {
	let (syntax_bytes, syntax_nodes) = admit_syntax(syntax, budget.0)?;
	budget.work(syntax_nodes)?;
	budget.reserve(syntax_bytes)?;
	let mut temp = Budget(budget.0);
	let (mut source, imports, nodes) = compile::source_work(syntax, temp.0)?;
	temp.work(nodes)?;
	temp.work(validate::node_count(&source.program)?)?;
	temp.reserve(decision_bytes(&source, &imports)?)?;
	let bank = linked.verified().captures();
	let draft_bytes = source.program.heap()?;
	temp.reserve(draft_bytes)?;
	let (scalars, retained) = if let Some(len) = width {
		if len > bank.scalars.len() {
			return Err(Error::invalid("structured scalar count"));
		}
		(ScalarSlots::Structured(len), 0)
	} else {
		let sites = compact(&mut source.program, &imports, temp.0)?;
		let retained = bytes::<ScalarSite>(sites.capacity())?;
		temp.reserve(retained)?;
		for (i, site) in sites.iter().enumerate() {
			if bank.scalars.get(i).map(crate::classical::ScalarValue::ty)
				!= Some(ScalarType::Float(FloatWidth::F64))
			{
				return Err(Error::invalid("missing binary64 caller capture").at(site.span));
			}
		}
		(ScalarSlots::Template(Arc::new(sites)), retained)
	};
	if imports.len() != linked.declarations().len() {
		return Err(Error::invalid("incomplete caller declarations"));
	}
	let local = source
		.program
		.regions
		.len()
		.checked_sub(imports.len())
		.ok_or_else(|| Error::invalid("caller region count"))?;
	let mut scratch = Budget(temp.0);
	captures(&source.program, local, linked, &scalars, &mut scratch)?;
	temp.0.nodes = scratch.0.nodes;
	let handles = declarations(&source, &imports, linked, width.is_some(), &mut temp)?;
	// Promotion has its own admission for the input draft.
	temp.release(draft_bytes);
	let source = source.promote(temp.0)?;
	temp.work(validate::node_count(&source.program)?)?;
	temp.reserve(bytes::<Import>(imports.len())?)?;
	let mut projection = Budget(temp.0);
	projection.reserve(source.program.heap()?)?;
	let declarations = imports.iter().map(|d| d.region).zip(&handles);
	let (program, targets) = resolve::project(source.program, declarations, projection.0)?;
	let (local, work) = linear::routines::lower_work(program, &source.gates, &targets, temp.0)?;
	temp.work(work)?;
	linked.check_caller(local, &mut temp)?;
	budget.0.nodes = temp.0.nodes;
	budget.reserve(retained)?;
	Ok(Caller {
		syntax_bytes,
		scalars,
	})
}

// Linkage appends imported scalars on first use, and assigns each imported
// payload the first available key. A structured caller may also own unused
// keys, including sparse ones. Never allocate by the largest key.
fn captures(
	caller: &crate::semantic::draft::Program,
	local: usize,
	linked: &Linked,
	slots: &ScalarSlots,
	budget: &mut Budget,
) -> Result<()> {
	use crate::ssa::{CoherentOperation, InstructionKind as K, RoutineBody, SnapshotId};
	use std::collections::BTreeMap;
	let p = linked.verified().program();
	let bank = linked.verified().captures();
	let prefix = match slots {
		ScalarSlots::Structured(n) => *n,
		ScalarSlots::Template(sites) => sites.len(),
	};
	let invalid = || Error::invalid("invalid local or imported capture");
	// A later use can still cover the right index after an earlier
	// operand was redirected. Retain the allocating owner's identity
	// while checking all uses, including dormant definitions.
	let mut scalars = Vec::new();
	let mut payloads = BTreeMap::new();
	let mut imported = |key, row, budget: &mut Budget| -> Result<()> {
		let owner = linked.imported_owner(row).ok_or_else(invalid)?;
		if payloads
			.last_key_value()
			.is_some_and(|(&last, _)| last >= key)
		{
			if payloads.get(&key) != Some(&owner) {
				return Err(invalid());
			}
		} else {
			budget.tree_entry::<usize, SnapshotId>(payloads.len())?;
			payloads.insert(key, owner);
		}
		Ok(())
	};
	for block in &p.blocks {
		if block.region.index() < local {
			continue;
		}
		budget.work(block.instructions.len())?;
		for item in &block.instructions {
			match item.kind {
				K::Capture { index, .. } => {
					let owner = linked.imported_owner(block.region).ok_or_else(invalid)?;
					let key = index.checked_sub(prefix).ok_or_else(invalid)?;
					if key == scalars.len() {
						budget.grow(&mut scalars, 1)?;
						scalars.push(owner);
					}
					if scalars.get(key) != Some(&owner) {
						return Err(invalid().at(item.span));
					}
				}
				K::Payload { capture } => imported(capture, block.region, budget)?,
				_ => {}
			}
		}
	}
	if prefix.checked_add(scalars.len()) != Some(bank.scalars.len()) {
		return Err(invalid());
	}
	for row in p.routines.iter().skip(local) {
		if let RoutineBody::Coherent(body) = &row.body {
			budget.work(body.instructions.len())?;
			for item in &body.instructions {
				if let CoherentOperation::Matrix { capture, .. } = item.operation {
					imported(capture, row.id, budget)?;
				}
			}
		}
	}
	budget.work(bank.quantum.len())?;
	for (index, &key) in bank.quantum.keys().enumerate() {
		if payloads.contains_key(&key) {
			if key != index {
				return Err(invalid());
			}
		} else if matches!(slots, ScalarSlots::Template(_)) {
			return Err(invalid());
		}
	}
	caller_captures(caller, bank, prefix, &payloads, budget)
}

fn caller_captures(
	caller: &crate::semantic::draft::Program,
	bank: &crate::ssa::Captures,
	prefix: usize,
	payloads: &std::collections::BTreeMap<usize, crate::ssa::SnapshotId>,
	budget: &mut Budget,
) -> Result<()> {
	use crate::{semantic::draft::InstructionKind as D, ssa::Type};
	for block in &caller.blocks {
		budget.work(block.instructions.len())?;
		for item in &block.instructions {
			let ok = match &item.kind {
				D::Capture { index, ty } => {
					*index < prefix
						&& bank
							.scalars
							.get(*index)
							.is_some_and(|value| *ty == Type::Scalar(value.ty()))
				}
				D::Payload {
					capture, places, ..
				} => {
					!payloads.contains_key(capture)
						&& bank
							.quantum
							.get(capture)
							.is_some_and(|payload| payload.num_wires() == places.len())
				}
				_ => true,
			};
			if !ok {
				return Err(Error::invalid("invalid local capture").at(item.span));
			}
		}
	}
	Ok(())
}

fn declarations(
	source: &compile::CheckedDraft,
	imports: &[compile::Import],
	linked: &Linked,
	structured: bool,
	temp: &mut Budget,
) -> Result<Vec<Declaration>> {
	temp.reserve(bytes::<Declaration>(imports.len())?)?;
	let mut handles = Vec::new();
	handles
		.try_reserve_exact(imports.len())
		.map_err(|_| Error::budget("stored declarations"))?;
	for (declaration, &id) in imports.iter().zip(linked.declarations()) {
		let row = linked
			.verified()
			.program()
			.routine(id)
			.ok_or_else(|| Error::invalid("unknown imported definition"))?;
		temp.work(row.parameters.len())?;
		if structured && declaration.capture != handles.len() {
			return Err(Error::invalid("invalid structured declaration key").at(declaration.span));
		}
		match declaration.interface {
			compile::ImportInterface::Procedure
				if !structured || row.kind != RoutineKind::Effectful =>
			{
				return Err(Error::invalid("invalid procedure declaration").at(declaration.span));
			}
			compile::ImportInterface::Gate { angles, .. } => {
				for id in row.parameters.iter().take(angles) {
					let slot = linked
						.verified()
						.program()
						.slots
						.get(id.index())
						.ok_or_else(|| Error::invalid("missing gate parameter"))?;
					if matches!(slot.ty, crate::ssa::Type::Qubit(_)) {
						return Err(Error::invalid("expected gate angles before qubits")
							.at(declaration.span));
					}
				}
			}
			compile::ImportInterface::Procedure => {}
		}
		let handle = match declaration.interface {
			compile::ImportInterface::Procedure => Declaration::Procedure(linked.routine(id)?),
			compile::ImportInterface::Gate { .. } => Declaration::Gate(match row.kind {
				RoutineKind::Unitary => Callee::Unitary(linked.routine(id)?),
				RoutineKind::Numerical => Callee::Numerical(linked.routine(id)?),
				RoutineKind::Effectful => {
					return Err(
						Error::invalid("procedure in a gate declaration").at(declaration.span)
					);
				}
			}),
		};
		declaration.check_handle(source, &handle)?;
		handles.push(handle);
	}
	Ok(handles)
}
