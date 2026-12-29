//! Before planning, reserve space for the live inputs and the indexing
//! structures. Before copying, admit just the selected rows, uses and angle
//! scratch. The independent verifier gets what remains after linking.
use super::super::bytes;
use super::{
	Captures, CompileLimits, Import, Op, Plan, QuantumPayload, Result, RoutineAngle, RoutineBody,
	RoutineProgram, SemanticError, VerifiedRoutineProgram, check, sum,
};
use crate::{
	Angle,
	diagnostic::ResourceKind,
	matrix::MatrixStorage,
	semantic::retained::Heap,
	ssa::{
		CoherentBody,
		bindings::{Action, BlockSource, Site},
	},
};
use std::{collections::BTreeSet, sync::Arc};

pub(super) struct Admission {
	pub(super) remaining: CompileLimits,
	matrices: BTreeSet<MatrixStorage>,
	histories: BTreeSet<*const super::FiniteHistory>,
	angle_peak: usize,
}

impl Admission {
	fn storage(&mut self, amount: usize) -> Result<()> {
		check(
			ResourceKind::StorageBytes,
			amount,
			self.remaining.storage_bytes,
		)?;
		self.remaining.storage_bytes = self
			.remaining
			.storage_bytes
			.checked_sub(amount)
			.ok_or_else(|| SemanticError::budget("link storage"))?;
		Ok(())
	}

	pub(super) fn work(&mut self, count: usize) -> Result<()> {
		check(ResourceKind::CompileNodes, count, self.remaining.nodes)?;
		self.remaining.nodes = self
			.remaining
			.nodes
			.checked_sub(count)
			.ok_or_else(|| SemanticError::budget("link work"))?;
		Ok(())
	}

	// BTree index nodes hold up to eleven pairs and twelve links. Reserve
	// roots separately, then allow a split per five keys. The allowances
	// also cover the growing work queue and simultaneous reallocations.
	pub(super) fn index(&mut self, count: usize) -> Result<()> {
		self.work(count)?;
		self.storage(bytes::<[u8; 512]>(count)?)
	}

	fn angle(&mut self, angle: &Angle) -> Result<()> {
		let nodes = usize::try_from(
			angle
				.equivalence_work_estimate()
				.map_err(|_| SemanticError::budget("angle nodes"))?,
		)
		.map_err(|_| SemanticError::budget("angle work"))?;
		self.work(nodes)?;
		// One substitution at a time. A leaf is renamed to one leaf.
		let scratch = bytes::<[u8; 2048]>(nodes)?;
		check(
			ResourceKind::StorageBytes,
			scratch,
			self.remaining.storage_bytes,
		)?;
		let heap = angle
			.retained_bytes()
			.map_err(|_| SemanticError::budget("angle storage"))?;
		self.angle_peak = self.angle_peak.max(sum([scratch, heap, heap, heap])?);
		check(
			ResourceKind::StorageBytes,
			self.angle_peak,
			self.remaining.storage_bytes,
		)
	}

	fn coherent(&mut self, body: &CoherentBody) -> Result<()> {
		self.index(sum([
			body.linear_arguments.len(),
			body.linear_outputs.len(),
			body.instructions.len(),
			body.phase.len(),
		])?)?;
		for phase in &body.phase {
			if let RoutineAngle::Expression(angle) = &phase.angle {
				self.angle(angle).map_err(|e| e.at(phase.span))?;
			}
		}
		for item in &body.instructions {
			self.index(sum([
				item.linear_results.len(),
				item.linear_operands.len(),
			])?)?;
			let angles = match &item.operation {
				Op::Gate { angles, .. } => angles.as_slice(),
				_ => &[],
			};
			for angle in angles.iter().chain(
				item.operation
					.bindings()
					.flat_map(|binding| &binding.angles),
			) {
				if let RoutineAngle::Expression(angle) = angle {
					self.angle(angle).map_err(|e| e.at(item.span))?;
				}
			}
		}
		Ok(())
	}

	fn history(&mut self, history: &Arc<super::FiniteHistory>) -> Result<()> {
		if self.histories.insert(Arc::as_ptr(history)) {
			self.storage(history.retained_bytes()?)?;
		}
		Ok(())
	}

	// The verifier's retained count already includes each matrix once per
	// owner. Count padded allocations once across all concurrent owners.
	fn captures(&mut self, bank: &Captures, verified: bool) -> Result<usize> {
		let entries = sum([bank.exact.len(), bank.quantum.len(), bank.scalars.len()])?;
		self.index(entries)?;
		// Capture records and the scalar Vec-to-Arc overlap at publication.
		self.storage(bytes::<[u8; 512]>(entries)?)?;
		if !verified {
			for angle in bank.exact.values() {
				self.angle(angle)?;
				self.storage(
					angle
						.retained_bytes()
						.map_err(|_| SemanticError::budget("exact capture storage"))?,
				)?;
			}
		}
		let mut local = BTreeSet::new();
		for payload in bank.quantum.values() {
			match payload {
				QuantumPayload::Matrix {
					matrix,
					control_states,
				} => {
					if !verified {
						self.storage(control_states.len())?;
					}
					local.insert(matrix.storage());
				}
				QuantumPayload::Channel(channel) => {
					self.index(channel.operators().len())?;
					local.extend(
						channel
							.operators()
							.iter()
							.map(crate::NumericalOperator::storage),
					);
				}
			}
		}
		let mut duplicate = 0;
		for key in local {
			if self.matrices.insert(key.clone()) {
				if !verified {
					self.storage(key.bytes())?;
				}
			} else {
				duplicate = sum([duplicate, key.bytes()])?;
			}
		}
		Ok(duplicate)
	}

	fn tables(&mut self, program: &RoutineProgram) -> Result<()> {
		if !program.source.is_empty() && program.source.len() != program.blocks.len() {
			return Err(SemanticError::invalid("incomplete source block map"));
		}
		self.index(sum([
			program.routines.len(),
			program.blocks.len(),
			program.slots.len(),
		])?)
	}

	pub(super) fn start(program: &RoutineProgram, limits: CompileLimits) -> Result<Self> {
		let mut admission = Self {
			remaining: limits,
			matrices: BTreeSet::new(),
			histories: BTreeSet::new(),
			angle_peak: 0,
		};
		admission.tables(program)?;
		// Small roots for the definition, value, origin and capture maps.
		admission.storage(24 * 1024)?;
		Ok(admission)
	}

	pub(super) fn pruning(owner: &VerifiedRoutineProgram, limits: CompileLimits) -> Result<Self> {
		let mut admission = Self::start(owner.program(), limits)?;
		admission.storage(owner.retained_bytes())?;
		// Selected successors, work queue and live block set.
		admission.index(owner.program().blocks.len())?;
		Ok(admission)
	}

	pub(super) fn recheck(mut self, owner: &VerifiedRoutineProgram) -> Result<CompileLimits> {
		// The verifier charges the same immutable bank in the new owner.
		self.remaining.storage_bytes = sum([self.remaining.storage_bytes, owner.capture_bytes()])?;
		Ok(self.remaining)
	}

	pub(super) fn inputs(
		caller: &RoutineProgram,
		captures: &Captures,
		imports: &[Import<'_>],
		limits: CompileLimits,
	) -> Result<Self> {
		let mut admission = Self::start(caller, limits)?;
		admission.index(imports.len())?;
		// One destination ID per declaration, including repeated aliases.
		admission.storage(bytes::<super::RoutineId>(imports.len())?)?;
		admission.captures(captures, false)?;
		let mut seen = BTreeSet::new();
		let mut lineages = BTreeSet::new();
		let mut files = BTreeSet::new();
		for import in imports {
			let entry = import.entry;
			if let Some(signs) = &entry.controls {
				admission.storage(sum([size_of_val(signs.as_ref()), size_of::<[usize; 2]>()])?)?;
			}
			if let Some(history) = &entry.history {
				admission.history(history)?;
			}
			if let Some(info) = &entry.lineage
				&& lineages.insert(entry.owner.snapshot())
			{
				// Input declarations stay live alongside the new declaration
				// list, even when several imports select the same owner.
				admission.storage(info.declaration_bytes()?)?;
				admission.index(sum([
					info.index_entries()?,
					// Additional file deduplication and destination maps.
					info.files.len(),
					info.files.len(),
				])?)?;
				for sources in info.source_storage() {
					if files.insert(Arc::as_ptr(sources)) {
						admission.storage(sources.retained_bytes())?;
					}
				}
				for history in info.histories.values() {
					admission.history(history)?;
				}
			}
			if !seen.insert(entry.owner.snapshot()) {
				continue;
			}
			admission.tables(entry.owner.program())?;
			let duplicate = admission.captures(entry.owner.captures(), true)?;
			admission.storage(
				entry
					.owner
					.retained_bytes()
					.checked_sub(duplicate)
					.ok_or_else(|| SemanticError::budget("shared matrix storage"))?,
			)?;
		}
		Ok(admission)
	}

	fn checkpoints(&mut self, record: &BlockSource) -> Result<()> {
		self.work(record.path.len())?;
		for block in &record.path {
			// Each checkpoint may contribute its own source to the map.
			self.index(block.steps.len())?;
			for step in &block.steps {
				let operands = match &step.action {
					Action::Scalar(_) => continue,
					Action::Barrier(places) => places,
					Action::Quantum {
						arguments,
						operands,
						site,
						..
					} => {
						if let Site::Edited(edit) = site {
							self.work(edit.radians.len())?;
							self.work(edit.original.controls.len())?;
							self.work(edit.emissions.len())?;
							for emission in &edit.emissions {
								self.work(emission.arguments.len())?;
								self.work(emission.operands.len())?;
								self.work(emission.modifiers.controls.len())?;
							}
						}
						self.work(arguments.len())?;
						operands
					}
				};
				self.work(operands.len())?;
				for place in operands {
					self.work(place.indices.len())?;
				}
			}
		}
		Ok(())
	}

	pub(super) fn copies(
		&mut self,
		plan: &Plan<'_>,
		template: Option<&RoutineProgram>,
	) -> Result<()> {
		let mut copied = 0;
		for (_, row) in &plan.rows {
			if let RoutineBody::Coherent(body) = &row.body {
				self.coherent(body)?;
			}
			copied = sum([copied, size_of_val(*row), row.heap()?])?;
		}
		for (source, block) in &plan.blocks {
			if let Some(record) = source.checkpoints(block.id) {
				self.checkpoints(record)?;
				copied = sum([copied, record.heap()?])?;
			}
			copied = sum([copied, size_of::<Option<BlockSource>>()])?;
			self.index(sum([
				block.instructions.len(),
				block.arguments.len(),
				block.linear_arguments.len(),
				block.linear_outputs.len(),
			])?)?;
			for item in &block.instructions {
				if let crate::ssa::InstructionKind::Call { modifiers, .. }
				| crate::ssa::InstructionKind::Gate { modifiers, .. } = &item.kind
					&& let crate::ssa::Repetition::Loop(factors) = &modifiers.repeat
				{
					self.work(factors.len())?;
					// A procedure view may append one known factor to the cloned
					// sequence. Allow doubling with both buffers live.
					let cells = sum([factors.len(), factors.len(), 4])?;
					copied = sum([copied, bytes::<crate::ssa::PowerFactor>(cells)?])?;
				}
				self.index(sum([
					item.results.len(),
					item.linear_results.len(),
					item.linear_operands.len(),
					usize::from(item.order.is_some()),
				])?)?;
			}
			copied = sum([copied, size_of_val(*block), block.heap()?])?;
		}
		for (_, slot) in &plan.slots {
			copied = sum([copied, size_of_val(*slot), slot.heap()?])?;
		}
		for (forward, _) in &plan.forwards {
			let count = forward.slots()?;
			self.index(count)?;
			copied = sum([copied, 2048, bytes::<[u8; 2048]>(count)?])?;
		}
		// Charge an unresolved template unless already reserved by the
		// stored caller projection. Pruning reserves its entire input at entry.
		if let Some(caller) = template {
			self.storage(caller.retained_bytes()?)?;
		}
		check(
			ResourceKind::StorageBytes,
			sum([copied, self.angle_peak])?,
			self.remaining.storage_bytes,
		)
	}

	pub(super) fn verification(mut self, captures: &Captures) -> Result<CompileLimits> {
		// Verification charges all output allocations including the shared
		// matrix set. Release precisely those previously counted inputs.
		for payload in captures.quantum.values() {
			match payload {
				QuantumPayload::Matrix { matrix, .. } => self.shared(&matrix.storage())?,
				QuantumPayload::Channel(channel) => {
					for matrix in channel.operators() {
						self.shared(&matrix.storage())?;
					}
				}
			}
		}
		Ok(self.remaining)
	}

	fn shared(&mut self, key: &MatrixStorage) -> Result<()> {
		if self.matrices.remove(key) {
			self.remaining.storage_bytes = sum([self.remaining.storage_bytes, key.bytes()])?;
		}
		Ok(())
	}
}
