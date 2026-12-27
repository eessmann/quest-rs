//! Source bindings retain the original checks. Only the final checked
//! snapshot of a mixed edit can support an equivalence claim.
use super::{
	BTreeMap, Block, BlockHandle, BlockId, Edited, Editor, Graph, Item, Replacement, ResolvedGate,
	Result, SnapshotId, StructuredOccurrence, StructuredQuantumRewrite, View, Window, Wire, ssa,
	view::Modifiers,
};
use crate::{Error, LanguageError};
use quest_language::{
	quantum::ControlState,
	ssa::{
		CallModifiers, CoherentOperation, RepeatCount, Repetition, RoutineAngle, RoutineBody,
		RoutineId, VerifiedRoutineProgram as Program,
		gate_edits::{self, GateEdit, StaticGate},
	},
};

type Calls = CallModifiers<Repetition>;
fn signs(controls: &[bool]) -> Vec<ControlState> {
	controls
		.iter()
		.map(|&positive| {
			if positive {
				ControlState::One
			} else {
				ControlState::Zero
			}
		})
		.collect()
}

fn controls(signs: &[ControlState], adjoint: bool) -> (Vec<bool>, bool) {
	(
		signs.iter().map(|&s| s == ControlState::One).collect(),
		adjoint,
	)
}

impl Modifiers for Calls {
	fn cost(&self) -> usize {
		self.controls.len()
	}
	fn controls(&self) -> Option<(Vec<bool>, bool)> {
		(self.repeat == Repetition::Fixed(RepeatCount::ONE))
			.then(|| controls(&self.controls, self.adjoint))
	}
	fn explicit(controls: &[bool], inverse: bool) -> Self {
		Self {
			controls: signs(controls),
			adjoint: inverse,
			..Self::default()
		}
	}
}

impl Graph for Program {
	type Id = RoutineId;
	type Modifiers = Calls;
	fn blocks(&self) -> &[Block<RoutineId, Calls>] {
		&self.program().blocks
	}
	fn handle(&self, id: BlockId) -> Option<BlockHandle> {
		self.block_handle(id)
	}
	fn snapshot(&self) -> SnapshotId {
		self.snapshot()
	}
	fn table_bytes(&self) -> Result<usize> {
		Ok(crate::classical::table_bytes(self).map_err(LanguageError::from)?)
	}
	fn input_bytes(&self) -> usize {
		self.retained_bytes()
	}
	fn routines(&self) -> &[ssa::Routine] {
		&self.program().routines
	}

	fn view<'a>(editor: &mut Editor<'a, Self>, handle: BlockHandle) -> Result<View<'a, RoutineId>> {
		let source = editor.source;
		let table = source.program();
		let block = source.block(handle).ok_or(Error::InvalidId)?;
		let row = table.routine(block.region).ok_or(Error::InvalidId)?;
		match &row.body {
			RoutineBody::ControlFlow { entry } => editor.cfg(
				block,
				&table.slots,
				&row.parameters,
				(row.id == table.entry).then_some(*entry),
			),
			RoutineBody::Coherent(body) => {
				let mut view = View::new(&table.slots);
				let budget = &mut editor.budget;
				let mut limits = budget.limits;
				limits.nodes = limits
					.nodes
					.min(budget.work.limit.saturating_sub(budget.work.used));
				let before = limits.nodes;
				let gates = source
					.static_gates(handle, &mut limits)
					.map_err(LanguageError::from)?;
				let spent = before.saturating_sub(limits.nodes);
				budget.work.charge(spent)?;
				budget.limits.nodes = budget.limits.nodes.saturating_sub(spent);
				budget.limits.storage_bytes = limits.storage_bytes;
				if let Some(gates) = gates {
					view.source_definition = Some(handle.id());
					editor.budget.charge(gates.len(), 320)?;
					view.items.reserve_exact(gates.len());
					let mut previous = None;
					for (position, gate) in gates.into_iter().enumerate() {
						let split = gate.as_ref().is_some_and(|gate| {
							previous
								.replace(gate.segment)
								.is_some_and(|segment| segment != gate.segment)
						});
						let resolved = if let Some(gate) = gate {
							editor.budget.charge(gate.item.linear_operands.len(), 128)?;
							editor.resolve(position, &gate)
						} else {
							None
						};
						let item = body.instructions.get(position).ok_or(Error::InvalidId)?;
						let step = match (resolved, &item.operation) {
							(Some(gate), _) => Item::Gate(gate),
							(None, CoherentOperation::Gate { gate, .. }) => Item::Unbound {
								gate: *gate,
								span: item.span,
							},
							_ => Item::Boundary,
						};
						view.items.push((split, step));
					}
				}
				Ok(view)
			}
		}
	}

	fn publish(mut editor: Editor<'_, Self>, windows: Vec<Window>) -> Result<Edited<Self>> {
		let owner = editor.source;
		let bytes = owner.table_bytes()?;
		let words = bytes.div_ceil(size_of::<usize>());
		editor.work().charge(words)?;
		if windows.is_empty() {
			owner
				.admit_unchanged(editor.budget.transfer(owner.retained_bytes())?)
				.map_err(LanguageError::from)?;
			return Ok(Edited {
				program: owner.clone(),
				rewrites: vec![],
				work: editor.work().used,
			});
		}
		let (cfg, edits) = editor.partition(windows)?;
		if !edits.is_empty() {
			editor.work().charge(words)?;
		}
		let edited = owner
			.edit_gates(&edits, editor.budget.transfer(owner.retained_bytes())?)
			.map_err(LanguageError::from)?;
		let base = edited.program;
		let mut rewrites = edited
			.rewrites
			.into_iter()
			.map(StructuredQuantumRewrite::from)
			.collect::<Vec<_>>();
		drop(edits);
		let program = if cfg.is_empty() {
			base
		} else {
			// Binding edits leave the CFG intact. Resolve its handles on
			// the original owner, then write into the edited table.
			if base.snapshot() != owner.snapshot() {
				editor.budget.charge(1, base.table_bytes()?)?;
			}
			// A pure deletion may remove the largest original ID. Any new
			// result was already allocated above that high-water mark.
			let ids = if rewrites.iter().any(|r| !r.outputs.is_empty()) {
				&base
			} else {
				owner
			};
			let mut values = ids
				.program()
				.value_allocator(editor.budget.limits)
				.map_err(LanguageError::from)?;
			let base_bytes = base.table_bytes()?;
			editor.budget.charge(1, base_bytes)?;
			editor
				.work()
				.charge(base_bytes.div_ceil(size_of::<usize>()))?;
			let mut candidate = base.program().clone();
			rewrites.extend(editor.write(
				cfg,
				&mut candidate.blocks,
				&mut values,
				&BTreeMap::new(),
			)?);
			rewrites.sort_unstable_by_key(|rewrite| {
				rewrite.inputs.first().map(|o| (o.block, o.instruction))
			});
			editor
				.work()
				.charge(base_bytes.div_ceil(size_of::<usize>()))?;
			candidate
				.verify_with_captures(
					owner.captures().clone(),
					editor.budget.transfer(base.retained_bytes())?,
				)
				.map_err(LanguageError::from)?
		};
		Ok(Edited {
			program,
			rewrites,
			work: editor.work().used,
		})
	}
}

impl From<gate_edits::Rewrite> for StructuredQuantumRewrite {
	fn from(edit: gate_edits::Rewrite) -> Self {
		Self {
			inputs: edit
				.inputs
				.into_iter()
				.map(|input| StructuredOccurrence {
					block: input.block,
					instruction: input.instruction,
					span: input.span,
				})
				.collect(),
			outputs: edit.outputs,
		}
	}
}

impl super::Budget {
	// The next verifier charges this live storage itself. Transfer the
	// reservation, leaving all other live tables and scratch charged.
	fn transfer(&self, bytes: usize) -> Result<super::CompileLimits> {
		let mut limits = self.limits;
		limits.storage_bytes = limits
			.storage_bytes
			.checked_add(bytes)
			.ok_or(Error::StorageLimit)?;
		Ok(limits)
	}
}

impl<'a> Editor<'a, Program> {
	fn partition(&mut self, windows: Vec<Window>) -> Result<(Vec<Window>, Vec<GateEdit>)> {
		let owner = self.source;
		self.budget.charge(windows.len(), 1024)?;
		let mut cfg = Vec::new();
		let mut edits = Vec::new();
		let mut previous = None;
		let mut windows = windows.into_iter().peekable();
		while let Some(window) = windows.peek() {
			let handle = window.block;
			if previous.is_some_and(|id| id >= handle.id()) {
				return Err(Error::InvalidId.into());
			}
			previous = Some(handle.id());
			let block = owner.block(handle).ok_or(Error::InvalidId)?;
			let row = owner
				.program()
				.routine(block.region)
				.ok_or(Error::InvalidId)?;
			let group = std::iter::from_fn(|| windows.next_if(|w| w.block == handle));
			match &row.body {
				RoutineBody::ControlFlow { .. } => cfg.extend(group),
				RoutineBody::Coherent(_) => {
					let view = self.block(handle)?;
					for plan in group {
						edits.push(self.coherent(&view, plan)?);
					}
				}
			}
		}
		Ok((cfg, edits))
	}

	#[cfg_attr(
		not(test),
		expect(dead_code, reason = "awaits checked worker and terminal callers")
	)]
	pub fn bound(source: &'a Program, limits: super::CompileLimits, work: usize) -> Result<Self> {
		Self::scan(source, &source.captures().scalars, limits, work)
	}
	fn resolve(&self, origin: usize, gate: &StaticGate<'_>) -> Option<ResolvedGate> {
		let item = gate.item;
		let CoherentOperation::Gate { gate: kind, angles } = &item.operation else {
			return None;
		};
		let arguments = angles
			.iter()
			.map(|angle| match angle {
				RoutineAngle::Value(id) => Some(*id),
				_ => None,
			})
			.collect::<Option<Vec<_>>>()?;
		let wires = gate
			.wires()
			.map(|(slot, index)| Wire { slot, index })
			.collect();
		ResolvedGate::resolve(
			origin,
			*kind,
			item.span,
			controls(&item.modifiers.controls, item.modifiers.adjoint),
			wires,
			arguments,
			&self.constants,
		)
	}

	fn coherent(&mut self, view: &View<'_, RoutineId>, window: Window) -> Result<GateEdit> {
		view.selection(&window, &mut self.budget)?;
		// The language accepts a disjoint static operation even when its
		// argument depends on a formal. Compiler windows stop at that use.
		let start = *window.positions.first().ok_or(Error::InvalidId)?;
		let end = *window.positions.last().ok_or(Error::InvalidId)?;
		let span = view.items.get(start..=end).ok_or(Error::InvalidId)?;
		self.budget.work.charge(span.len())?;
		if span.iter().any(|(_, item)| !matches!(item, Item::Gate(_))) {
			return Err(Error::InvalidId.into());
		}
		let Replacement::Gates(replacements) = window.replacement else {
			return Err(Error::InvalidId.into());
		};
		self.budget.charge(window.positions.len(), 512)?;
		self.budget.charge(replacements.len(), 512)?;
		let mut gates = Vec::with_capacity(replacements.len());
		for gate in replacements {
			let (kind, adjoint, explicit) = gate.emission()?;
			let controls = signs(explicit);
			gates.push(gate_edits::Gate {
				origin: gate.origin,
				kind,
				arguments: gate.arguments,
				wires: gate.wires.into_iter().map(|w| (w.slot, w.index)).collect(),
				controls,
				adjoint,
			});
		}
		let interface = window
			.interface
			.map(|order| order.into_iter().map(|w| (w.slot, w.index)).collect());
		Ok(GateEdit {
			block: window.block,
			positions: window.positions,
			gates,
			interface,
		})
	}
}
