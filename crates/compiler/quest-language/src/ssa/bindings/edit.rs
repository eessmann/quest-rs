//! Replace source-backed builtins while preserving caller work. The compiler
//! chooses the windows and establishes rewrite equivalence.
#[cfg(test)]
mod tests;

use super::{Action, BlockSource, EditedSite, Emission, Site, Target};
use crate::{
	SourceSpan,
	diagnostic::ResourceKind,
	semantic::{CompileLimits, SemanticError as Error, retained::sum},
	ssa::{
		BlockHandle, BlockId, CallModifiers, CoherentBody, CoherentInstruction,
		CoherentOperation as Op, LinearId, LinearType, RepeatCount, RoutineAngle, RoutineBody,
		SlotId, ValueAllocator, ValueId, VerifiedRoutineProgram,
	},
};
use std::collections::BTreeMap;

type Result<T> = std::result::Result<T, Error>;
pub type Wire = (SlotId, usize);

/// Select increasing current instruction indices from one binding block.
/// Multiple windows must be sorted by block then instruction. Each
/// replacement is emitted at the last selected position.
pub struct GateEdit {
	pub block: BlockHandle,
	pub positions: Vec<usize>,
	pub gates: Vec<Gate>,
	/// Order all selected wires for reporting. If omitted, use each
	/// emitted gate's operand order.
	pub interface: Option<Vec<Wire>>,
}

pub struct Gate {
	/// One selected input provides this gate's source span.
	pub origin: usize,
	pub kind: crate::GateKind,
	/// Use radians from any selected gate, including implicit conversions.
	pub arguments: Vec<ValueId>,
	/// Explicit controls first, then intrinsic controls and targets.
	pub wires: Vec<Wire>,
	pub controls: Vec<crate::quantum::ControlState>,
	pub adjoint: bool,
}

pub struct Occurrence {
	pub block: BlockId,
	pub instruction: usize,
	pub span: Option<SourceSpan>,
}

pub struct Rewrite {
	pub inputs: Vec<Occurrence>,
	pub outputs: Vec<LinearId>,
}

pub struct Edited {
	pub program: VerifiedRoutineProgram,
	pub rewrites: Vec<Rewrite>,
}

fn invalid() -> Error {
	Error::invalid("expected a static gate window in this snapshot")
}

struct Budget<'a>(&'a mut CompileLimits);

impl Budget<'_> {
	fn charge(&mut self, count: usize, unit: usize) -> Result<()> {
		let bytes = count
			.checked_mul(unit)
			.ok_or_else(|| Error::budget("gate edit storage overflow"))?;
		self.0.nodes = self.0.nodes.checked_sub(count).ok_or_else(|| {
			Error::limit(
				ResourceKind::CompileNodes,
				count,
				self.0.nodes,
				"gate edit work",
			)
		})?;
		self.0.storage_bytes = self.0.storage_bytes.checked_sub(bytes).ok_or_else(|| {
			Error::limit(
				ResourceKind::StorageBytes,
				bytes,
				self.0.storage_bytes,
				"gate edit storage",
			)
		})?;
		Ok(())
	}
}

impl VerifiedRoutineProgram {
	/// Publish one independently verified snapshot, or preserve the
	/// previous snapshot for an empty batch. Equivalence of the selected
	/// and emitted gates is the caller's responsibility.
	/// # Errors
	/// Rejects stale or inconsistent edits and exhausted limits.
	#[doc(hidden)]
	pub fn edit_gates(&self, edits: &[GateEdit], limits: CompileLimits) -> Result<Edited> {
		if edits.is_empty() {
			return Ok(Edited {
				program: self.clone(),
				rewrites: vec![],
			});
		}
		let mut remaining = limits;
		let mut budget = Budget(&mut remaining);
		budget.charge(1, self.retained_bytes())?;
		// Candidate clone, traversal and growth of replacement vectors.
		let bytes = self
			.retained_bytes()
			.checked_sub(self.capture_bytes())
			.ok_or_else(invalid)?;
		budget.charge(bytes.div_ceil(size_of::<usize>()), size_of::<[usize; 3]>())?;
		budget.charge(edits.len(), 4096)?;
		let mut values = self.program().value_allocator(limits)?;
		let mut program = self.program().clone();
		let mut rewrites = Vec::with_capacity(edits.len());
		let mut previous = None;
		for edits in edits.chunk_by(|a, b| a.block == b.block) {
			let handle = edits.first().ok_or_else(invalid)?.block;
			if previous.is_some_and(|id| id >= handle.id()) {
				return Err(invalid());
			}
			previous = Some(handle.id());
			let id = self.block(handle).ok_or_else(invalid)?.region;
			let record = program
				.source
				.get_mut(handle.id().index())
				.and_then(Option::as_mut)
				.ok_or_else(invalid)?;
			let RoutineBody::Coherent(body) = &mut program
				.routines
				.get_mut(id.index())
				.ok_or_else(invalid)?
				.body
			else {
				return Err(invalid());
			};
			let slots = self.coherent_slots(id).ok_or_else(invalid)?;

			let mut writer = Writer::new(body, slots, &mut budget)?;
			let view = self.static_gates(handle, budget.0)?.ok_or_else(invalid)?;
			for edit in edits {
				rewrites.push(writer.select(&view, edit, &mut values, &mut budget)?);
			}
			writer.apply(body, record, slots)?;
		}
		// The new publication shares the immutable capture bank.
		budget.0.storage_bytes = sum([budget.0.storage_bytes, self.capture_bytes()])?;
		let program = program.verify_with_captures(self.captures().clone(), *budget.0)?;
		Ok(Edited { program, rewrites })
	}
}

/// The ordinal within the current definition and its binding block are
/// the report coordinates. Keep the original source position private.
pub struct StaticGate<'a> {
	pub item: &'a CoherentInstruction,
	slots: &'a [usize],
	pub segment: (usize, usize),
	original: usize,
	emission: Option<&'a Emission>,
}

impl StaticGate<'_> {
	/// Return explicit controls, intrinsic controls and targets in the
	/// compiler's interface order. Each source formal has width one.
	pub fn wires(&self) -> impl Iterator<Item = Wire> {
		self.operands().map(|(_, wire)| wire)
	}

	// Keep the current body's operand ordinal for composing earlier
	// projections through a new edit.
	fn operands(&self) -> impl Iterator<Item = (usize, Wire)> {
		let operands = self
			.slots
			.iter()
			.zip(&self.item.linear_operands)
			.enumerate();
		let prefix = self
			.slots
			.len()
			.saturating_sub(self.item.modifiers.controls.len());
		operands
			.clone()
			.skip(prefix)
			.chain(operands.take(prefix))
			.map(|(index, (&slot, value))| (index, (SlotId::new(value.owner(), slot), 0)))
	}
}

impl VerifiedRoutineProgram {
	/// One entry per current instruction. A missing gate or a change
	/// of segment is a boundary, including a source-only checkpoint.
	/// # Errors
	/// Rejects stale handles and exhausted limits.
	#[doc(hidden)]
	pub fn static_gates(
		&self,
		handle: BlockHandle,
		remaining: &mut CompileLimits,
	) -> Result<Option<Vec<Option<StaticGate<'_>>>>> {
		let table = self.program();
		let row = table
			.routine(self.block(handle).ok_or_else(invalid)?.region)
			.ok_or_else(invalid)?;
		let RoutineBody::Coherent(body) = &row.body else {
			return Ok(None);
		};
		let Some(record) = table
			.source
			.get(handle.id().index())
			.and_then(Option::as_ref)
		else {
			return Ok(None);
		};
		let width = body
			.linear_arguments
			.len()
			.checked_sub(1)
			.ok_or_else(invalid)?;
		let mut slots = self
			.coherent_slots(row.id)
			.and_then(|s| s.get(width..))
			.ok_or_else(invalid)?;
		let mut budget = Budget(remaining);
		budget.charge(body.instructions.len(), size_of::<Option<StaticGate>>())?;
		budget.charge(slots.len(), 0)?;
		let mut view = Vec::with_capacity(body.instructions.len());
		budget.charge(record.path.len(), 0)?;
		for block in &record.path {
			budget.charge(block.steps.len(), 0)?;
			let mut first = 0;
			for step in &block.steps {
				let (gate, count, edited) = match &step.action {
					Action::Scalar(_) => continue,
					Action::Quantum {
						target,
						operands,
						site: Site::Operation(_),
						..
					} => (
						matches!(target, Target::Gate(_))
							&& operands.iter().all(|p| p.indices.is_empty()),
						1,
						None,
					),
					Action::Quantum {
						site: Site::Edited(edit),
						..
					} => (true, edit.emissions.len(), Some(edit)),
					_ => {
						first = step.instruction.saturating_add(1);
						continue;
					}
				};
				for ordinal in 0..count {
					let item = body.instructions.get(view.len()).ok_or_else(invalid)?;
					let (wires, rest) = slots
						.split_at_checked(item.linear_operands.len())
						.ok_or_else(invalid)?;
					slots = rest;
					if gate && item.modifiers.repeat == RepeatCount::ONE {
						let emission = edited.and_then(|e| e.emissions.get(ordinal));
						view.push(Some(StaticGate {
							item,
							slots: wires,
							segment: (block.index, first),
							original: emission.map_or(step.instruction, |e| e.origin),
							emission,
						}));
					} else {
						first = step.instruction.saturating_add(1);
						view.push(None);
					}
				}
			}
		}
		Ok(Some(view))
	}
}

type Projection = (usize, usize);

#[derive(Default)]
struct Selected {
	wires: BTreeMap<Wire, Projection>,
	arguments: BTreeMap<ValueId, Projection>,
}

impl Selected {
	// Compose projections directly to original checks. The edited candidate
	// never needs to retain the preceding executable or its edit history.
	fn include(&mut self, gate: &StaticGate<'_>, budget: &mut Budget<'_>) -> Result<()> {
		let Op::Gate { angles, .. } = &gate.item.operation else {
			return Err(invalid());
		};
		budget.charge(gate.slots.len(), 256)?;
		budget.charge(angles.len(), 256)?;
		for (ordinal, (position, wire)) in gate.operands().enumerate() {
			let reference = if let Some(emission) = gate.emission {
				*emission.operands.get(position).ok_or_else(invalid)?
			} else {
				(gate.original, ordinal)
			};
			self.wires.insert(wire, reference);
		}
		for (position, angle) in angles.iter().enumerate() {
			let RoutineAngle::Value(id) = angle else {
				return Err(invalid());
			};
			let reference = if let Some(emission) = gate.emission {
				*emission.arguments.get(position).ok_or_else(invalid)?
			} else {
				(gate.original, position)
			};
			self.arguments.insert(*id, reference);
		}
		Ok(())
	}
}

struct Replacement {
	emission: Emission,
	wires: Vec<SlotId>,
	item: CoherentInstruction,
}

struct Writer {
	selected: BTreeMap<usize, Vec<Replacement>>,
	current: BTreeMap<usize, LinearId>,
	count: usize,
	instructions: Vec<CoherentInstruction>,
}

impl Writer {
	fn new(body: &CoherentBody, slots: &[usize], budget: &mut Budget<'_>) -> Result<Self> {
		let width = body
			.linear_arguments
			.len()
			.checked_sub(1)
			.ok_or_else(invalid)?;
		budget.charge(width, 256)?;
		let current = slots
			.iter()
			.take(width)
			.copied()
			.zip(body.linear_arguments.iter().map(|v| v.id))
			.collect();
		Ok(Self {
			selected: BTreeMap::new(),
			current,
			count: body.instructions.len(),
			instructions: vec![],
		})
	}

	fn select(
		&mut self,
		view: &[Option<StaticGate<'_>>],
		edit: &GateEdit,
		values: &mut ValueAllocator,
		budget: &mut Budget<'_>,
	) -> Result<Rewrite> {
		let anchor = *edit.positions.last().ok_or_else(invalid)?;
		let get = |index: usize| view.get(index).and_then(Option::as_ref).ok_or_else(invalid);
		let segment = get(anchor)?.segment;
		let mut selected = Selected::default();
		budget.charge(edit.positions.len(), 512)?;
		let mut inputs = Vec::with_capacity(edit.positions.len());
		for &instruction in &edit.positions {
			if self
				.selected
				.last_key_value()
				.is_some_and(|(&prev, _)| prev >= instruction)
			{
				return Err(invalid());
			}
			let gate = get(instruction)?;
			if gate.segment != segment {
				return Err(invalid());
			}
			selected.include(gate, budget)?;
			inputs.push(Occurrence {
				block: edit.block.id(),
				instruction,
				span: gate.item.span,
			});
			self.selected.insert(instruction, vec![]);
		}
		// The compiler may omit intervening gates only when they are
		// disjoint from the whole interface, including later inputs.
		let first = *edit.positions.first().ok_or_else(invalid)?;
		for index in first..anchor {
			if edit.positions.binary_search(&index).is_ok() {
				continue;
			}
			let gate = get(index)?;
			budget.charge(gate.slots.len(), 0)?;
			if gate.wires().any(|wire| selected.wires.contains_key(&wire)) {
				return Err(invalid());
			}
		}
		let mut order = BTreeMap::new();
		if let Some(interface) = &edit.interface {
			if interface.len() != selected.wires.len() {
				return Err(invalid());
			}
			for (position, &wire) in interface.iter().enumerate() {
				if !selected.wires.contains_key(&wire) || order.insert(wire, position).is_some() {
					return Err(invalid());
				}
			}
		}
		budget.charge(edit.gates.len(), 2048)?;
		let mut outputs = Vec::new();
		let mut replacements = Vec::with_capacity(edit.gates.len());
		for gate in &edit.gates {
			if edit.positions.binary_search(&gate.origin).is_err() {
				return Err(invalid());
			}
			let source = get(gate.origin)?;
			let (replacement, results) = emit(&selected, gate, source, &order, values, budget)?;
			outputs.extend(results);
			replacements.push(replacement);
		}
		self.count = sum([
			self.count.checked_sub(inputs.len()).ok_or_else(invalid)?,
			replacements.len(),
		])?;
		self.selected.insert(anchor, replacements);
		Ok(Rewrite { inputs, outputs })
	}

	fn apply(
		mut self,
		body: &mut CoherentBody,
		record: &mut BlockSource,
		slots: &[usize],
	) -> Result<()> {
		let width = body
			.linear_arguments
			.len()
			.checked_sub(1)
			.ok_or_else(invalid)?;
		let (formals, mut operands) = slots.split_at_checked(width).ok_or_else(invalid)?;
		let mut input = std::mem::take(&mut body.instructions)
			.into_iter()
			.enumerate();
		self.instructions = Vec::with_capacity(self.count);
		for step in record.path.iter_mut().flat_map(|block| &mut block.steps) {
			let Action::Quantum { site, .. } = &mut step.action else {
				continue;
			};
			let start = self.instructions.len();
			match site {
				Site::Collision(_) => (),
				Site::Phase(index) => {
					body.phase
						.get_mut(*index)
						.ok_or_else(invalid)?
						.before_instruction = start;
				}
				Site::Operation(position) => {
					if !self.selected.contains_key(position) {
						*position = start;
						let (_, item) = input.next().ok_or_else(invalid)?;
						operands = self.retain(item, operands)?;
						continue;
					}
					let (position, item) = input.next().ok_or_else(invalid)?;
					let Op::Gate { angles, .. } = &item.operation else {
						return Err(invalid());
					};
					let radians = angles
						.iter()
						.map(|angle| match angle {
							RoutineAngle::Value(id) => Ok(*id),
							_ => Err(invalid()),
						})
						.collect::<Result<_>>()?;
					operands = operands
						.get(item.linear_operands.len()..)
						.ok_or_else(invalid)?;
					let emissions = self.emit_at(position)?;
					*site = Site::Edited(Box::new(EditedSite {
						start,
						original: item.modifiers,
						radians,
						emissions,
					}));
				}
				Site::Edited(edit) => {
					edit.start = start;
					let mut updated = Vec::new();
					for old in std::mem::take(&mut edit.emissions) {
						let (position, item) = input.next().ok_or_else(invalid)?;
						if self.selected.contains_key(&position) {
							operands = operands
								.get(item.linear_operands.len()..)
								.ok_or_else(invalid)?;
							updated.extend(self.emit_at(position)?);
						} else {
							operands = self.retain(item, operands)?;
							updated.push(old);
						}
					}
					edit.emissions = updated;
				}
			}
		}
		if input.next().is_some() || !self.selected.is_empty() {
			return Err(invalid());
		}
		body.instructions = self.instructions;
		for (slot, id) in formals.iter().zip(&mut body.linear_outputs) {
			*id = *self.current.get(slot).ok_or_else(invalid)?;
		}
		Ok(())
	}

	fn retain<'a>(
		&mut self,
		mut item: CoherentInstruction,
		slots: &'a [usize],
	) -> Result<&'a [usize]> {
		let (operands, rest) = slots
			.split_at_checked(item.linear_operands.len())
			.ok_or_else(invalid)?;
		for ((input, output), slot) in item
			.linear_operands
			.iter_mut()
			.zip(&item.linear_results)
			.zip(operands)
		{
			let value = self.current.get_mut(slot).ok_or_else(invalid)?;
			*input = std::mem::replace(value, output.id);
		}
		self.instructions.push(item);
		Ok(rest)
	}

	fn emit_at(&mut self, index: usize) -> Result<Vec<Emission>> {
		let replacements = self.selected.remove(&index).ok_or_else(invalid)?;
		let mut emissions = Vec::with_capacity(replacements.len());
		for Replacement {
			emission,
			wires,
			mut item,
		} in replacements
		{
			for (slot, result) in wires.iter().zip(&item.linear_results) {
				let value = self.current.get_mut(&slot.index()).ok_or_else(invalid)?;
				item.linear_operands
					.push(std::mem::replace(value, result.id));
			}
			self.instructions.push(item);
			emissions.push(emission);
		}
		Ok(emissions)
	}
}

fn emit(
	selected: &Selected,
	gate: &Gate,
	source: &StaticGate<'_>,
	order: &BTreeMap<Wire, usize>,
	values: &mut ValueAllocator,
	budget: &mut Budget<'_>,
) -> Result<(Replacement, Vec<LinearId>)> {
	let n = gate.wires.len();
	budget.charge(n, 512)?;
	budget.charge(gate.arguments.len(), 512)?;
	let controls = gate.controls.len();
	if controls > n {
		return Err(invalid());
	}
	let mut operands = Vec::with_capacity(n);
	let mut wires = Vec::with_capacity(n);
	let mut linear_results = Vec::with_capacity(n);
	let mut results = Vec::with_capacity(n);
	for (ordinal, &wire) in gate.wires.iter().enumerate() {
		operands.push(*selected.wires.get(&wire).ok_or_else(invalid)?);
		wires.push(wire.0);
		let value = values.allocate_linear(LinearType::Qubit)?;
		results.push((order.get(&wire).copied().unwrap_or(ordinal), value.id));
		linear_results.push(value);
	}
	operands.rotate_left(controls);
	wires.rotate_left(controls);
	linear_results.rotate_left(controls);
	let arguments = gate
		.arguments
		.iter()
		.map(|id| selected.arguments.get(id).copied().ok_or_else(invalid))
		.collect::<Result<_>>()?;
	let angles = gate
		.arguments
		.iter()
		.copied()
		.map(RoutineAngle::Value)
		.collect();
	let modifiers = CallModifiers {
		controls: gate.controls.clone(),
		adjoint: gate.adjoint,
		repeat: RepeatCount::ONE,
	};
	let emission = Emission {
		origin: source.original,
		arguments,
		operands,
		modifiers: modifiers.clone(),
	};
	let item = CoherentInstruction {
		operation: Op::Gate {
			gate: gate.kind,
			angles,
		},
		modifiers,
		span: source.item.span,
		linear_operands: Vec::with_capacity(n),
		linear_results,
	};
	results.sort_unstable();
	Ok((
		Replacement {
			emission,
			wires,
			item,
		},
		results.into_iter().map(|(_, id)| id).collect(),
	))
}
