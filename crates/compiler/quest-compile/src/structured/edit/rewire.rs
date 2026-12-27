//! A retained definition keeps its ID. Suppress a selected operation by
//! keeping each operand's current version until its next actual use.
use super::{
	BTreeMap, Block, Budget, Instruction, K, LinearId, Replacement, ResolvedGate, Result, SlotId,
	StructuredOccurrence, StructuredQuantumRewrite, View, Window, Wire, view::Position,
};

use super::view::Modifiers;
use crate::{Error, LanguageError};
use quest_language::ssa::CallArgument;
use quest_language::{
	SourceSpan,
	ssa::{LinearType, ValueAllocator},
};
use std::{collections::BTreeSet, iter::Enumerate, vec::IntoIter};

pub(super) struct Writer<'a, 'b, R, M> {
	view: View<'a, R>,
	budget: &'b mut Budget,
	values: &'b mut ValueAllocator,
	current: BTreeMap<Position, LinearId>,
	open: BTreeMap<SlotId, Vec<usize>>,
	input: Enumerate<IntoIter<Instruction<R, M>>>,
	output: Vec<Instruction<R, M>>,
}

impl<'a, 'b, R: Copy, M: Modifiers> Writer<'a, 'b, R, M> {
	pub fn new(
		view: View<'a, R>,
		block: &mut Block<R, M>,
		budget: &'b mut Budget,
		values: &'b mut ValueAllocator,
	) -> Result<Self> {
		let instructions = std::mem::take(&mut block.instructions);
		budget.charge(instructions.len(), size_of::<Instruction<R, M>>())?;
		let current = block
			.linear_arguments
			.iter()
			.filter_map(|v| Some((*view.positions.get(&v.id)?, v.id)))
			.collect();
		Ok(Self {
			view,
			budget,
			values,
			current,
			open: BTreeMap::new(),
			output: Vec::with_capacity(instructions.len()),
			input: instructions.into_iter().enumerate(),
		})
	}

	fn remap(&self, id: LinearId) -> Result<LinearId> {
		let Some(key) = self.view.positions.get(&id) else {
			// Checked selections and order tokens are opaque to edits.
			return Ok(id);
		};
		Ok(*self.current.get(key).ok_or(Error::InvalidId)?)
	}

	fn retain(&mut self, mut item: Instruction<R, M>) -> Result<()> {
		match &item.kind {
			K::Take { .. } | K::Put => {
				let input = item.linear_operands.first().ok_or(Error::InvalidId)?;
				let Some(&Position::Slot(slot)) = self.view.positions.get(input) else {
					return Err(Error::InvalidId.into());
				};
				if let K::Take { indices } = &item.kind {
					self.budget.charge(indices.len(), 128)?;
					self.open.insert(slot, indices.clone());
				} else {
					self.open.remove(&slot);
				}
			}
			_ => (),
		}
		for id in &mut item.linear_operands {
			let original = *id;
			*id = self.remap(original)?;
			if let Some(key) = self.view.positions.get(&original) {
				self.current.remove(key);
			}
		}
		for def in &item.linear_results {
			if let Some(key) = self.view.positions.get(&def.id) {
				self.current.insert(*key, def.id);
			}
		}
		self.output.push(item);
		Ok(())
	}

	// Keep all intervening operations in place. Only literal constants,
	// static register administration and disjoint resolved gates are safe.
	fn select(
		&mut self,
		window: &Window,
		selected: &BTreeSet<Wire>,
	) -> Result<Vec<StructuredOccurrence>> {
		let mut inputs = Vec::new();
		for &instruction in &window.positions {
			loop {
				let (position, item) = self.input.next().ok_or(Error::InvalidId)?;
				if position == instruction {
					self.budget.charge(1, 256)?;
					inputs.push(StructuredOccurrence {
						block: window.block.id(),
						instruction,
						span: item.span,
					});
					break;
				}
				if position > instruction {
					return Err(Error::InvalidId.into());
				}
				if !inputs.is_empty()
					&& !matches!(item.kind, K::Constant(_) | K::Take { .. } | K::Put)
				{
					let intervening = self.view.gate(position).ok_or(Error::InvalidId)?;
					if intervening.wires.iter().any(|wire| selected.contains(wire)) {
						return Err(Error::InvalidId.into());
					}
				}
				self.retain(item)?;
			}
		}
		if inputs.is_empty() {
			return Err(Error::InvalidId.into());
		}
		Ok(inputs)
	}

	pub fn replace(
		&mut self,
		window: Window,
		oracles: &BTreeMap<usize, R>,
	) -> Result<StructuredQuantumRewrite> {
		let (selected, order) = self.view.selection(&window, self.budget)?;
		let inputs = self.select(&window, &selected)?;
		let span = inputs.first().and_then(|input| input.span);
		if matches!(&window.replacement, Replacement::Gates(gates) if gates.is_empty()) {
			return Ok(StructuredQuantumRewrite {
				inputs,
				outputs: Vec::new(),
			});
		}
		let prior = self.prepare(
			&selected,
			span,
			matches!(window.replacement, Replacement::Oracle(_)),
		)?;
		let mut outputs = Vec::new();
		match window.replacement {
			Replacement::Oracle(capture) => {
				let wires = window.interface.ok_or(Error::InvalidId)?;
				let region = *oracles.get(&capture).ok_or(Error::InvalidId)?;
				self.budget.charge(wires.len(), 384)?;
				let kind = K::Call {
					region,
					arguments: vec![CallArgument::Quantum; wires.len()],
					modifiers: M::explicit(&[], false),
					memory: None,
				};
				outputs = self.emit(kind, &wires, span, &order)?;
			}
			Replacement::Gates(gates) => {
				for gate in gates {
					let kind = gate.kind()?;
					outputs.extend(self.emit(kind, &gate.wires, gate.span, &order)?);
				}
			}
		}
		for (slot, out) in prior {
			self.reshape(slot, out, span)?;
		}
		Ok(StructuredQuantumRewrite { inputs, outputs })
	}

	fn emit(
		&mut self,
		kind: K<R, M>,
		wires: &[Wire],
		span: Option<SourceSpan>,
		order: &BTreeMap<Wire, usize>,
	) -> Result<Vec<LinearId>> {
		self.budget.charge(1, 1024)?;
		let mut operands = Vec::with_capacity(wires.len());
		let mut results = Vec::with_capacity(wires.len());
		let mut outputs = Vec::with_capacity(wires.len());
		let mut used = BTreeSet::new();
		for (ordinal, &wire) in wires.iter().enumerate() {
			if !used.insert(wire) {
				return Err(Error::InvalidId.into());
			}
			let value = self
				.values
				.allocate_linear(LinearType::Qubit)
				.map_err(LanguageError::from)?;
			let prior = self
				.current
				.insert(self.view.key(wire), value.id)
				.ok_or(Error::InvalidId)?;
			operands.push(prior);
			outputs.push((order.get(&wire).copied().unwrap_or(ordinal), value.id));
			results.push(value);
		}
		self.output.push(Instruction {
			kind,
			span,
			results: vec![],
			linear_operands: operands,
			linear_results: results,
			order: None,
		});
		outputs.sort_unstable();
		Ok(outputs.into_iter().map(|(_, id)| id).collect())
	}

	pub fn finish(mut self, block: &mut Block<R, M>) -> Result<()> {
		while let Some((_, item)) = self.input.next() {
			self.retain(item)?;
		}
		for id in &mut block.linear_outputs {
			*id = self.remap(*id)?;
		}
		block.instructions = self.output;
		Ok(())
	}
}

impl ResolvedGate {
	fn kind<R, M: Modifiers>(&self) -> Result<K<R, M>> {
		let (gate, adjoint, explicit) = self.emission()?;
		Ok(K::Gate {
			gate,
			arguments: self.arguments.clone(),
			modifiers: M::explicit(explicit, adjoint),
		})
	}
}

impl<R: Copy, M: Modifiers> Writer<'_, '_, R, M> {
	// A replacement may need elements that a retained put already restored.
	// Rebuild only those tuples, then recover the original shapes at the end.
	fn prepare(
		&mut self,
		selected: &BTreeSet<Wire>,
		span: Option<SourceSpan>,
		call: bool,
	) -> Result<BTreeMap<SlotId, Vec<usize>>> {
		self.budget.charge(selected.len(), 384)?;
		let mut required = BTreeMap::<SlotId, Vec<usize>>::new();
		for &wire in selected {
			if let Position::Element(_) = self.view.key(wire) {
				required.entry(wire.slot).or_default().push(wire.index);
			}
		}
		if call {
			self.budget.charge(self.open.len(), 384)?;
			self.budget.work.charge(self.current.len())?;
			if self.current.keys().any(|p| matches!(p, Position::Held(_))) {
				return Err(Error::InvalidId.into());
			}
			// A call can leave only its own operand elements out.
			for slot in self.open.keys() {
				required.entry(*slot).or_default();
			}
		}
		let mut prior = BTreeMap::new();
		for (slot, indices) in required {
			if (call
				&& self
					.open
					.get(&slot)
					.is_some_and(|old| old.len() != indices.len()))
				|| !indices.iter().all(|&index| {
					self.current
						.contains_key(&Position::Element(Wire { slot, index }))
				}) {
				prior.insert(slot, self.reshape(slot, indices, span)?);
			}
		}
		Ok(prior)
	}

	fn reshape(
		&mut self,
		slot: SlotId,
		indices: Vec<usize>,
		span: Option<SourceSpan>,
	) -> Result<Vec<usize>> {
		let width = self.view.width(slot)?;
		let key = Position::Slot(slot);
		let mut current = *self.current.get(&key).ok_or(Error::InvalidId)?;
		let old = self.open.remove(&slot).unwrap_or_default();
		if !old.is_empty() {
			self.budget.charge(1, 1024)?;
			self.budget.charge(old.len(), 64)?;
			let mut operands = vec![current];
			for &index in &old {
				operands.push(
					self.current
						.remove(&Position::Element(Wire { slot, index }))
						.ok_or(Error::InvalidId)?,
				);
			}
			let whole = self
				.values
				.allocate_linear(LinearType::Register { width, out: vec![] })
				.map_err(LanguageError::from)?;
			current = whole.id;
			self.output.push(Instruction {
				kind: K::Put,
				linear_operands: operands,
				linear_results: vec![whole],
				results: vec![],
				order: None,
				span,
			});
		}
		if !indices.is_empty() {
			self.budget.charge(1, 1024)?;
			self.budget.charge(indices.len(), 512)?;
			let remainder = self
				.values
				.allocate_linear(LinearType::Register {
					width,
					out: indices.clone(),
				})
				.map_err(LanguageError::from)?;
			let input = current;
			current = remainder.id;
			let mut results = vec![remainder];
			for &index in &indices {
				let value = self
					.values
					.allocate_linear(LinearType::Qubit)
					.map_err(LanguageError::from)?;
				self.current
					.insert(Position::Element(Wire { slot, index }), value.id);
				results.push(value);
			}
			self.open.insert(slot, indices.clone());
			self.output.push(Instruction {
				kind: K::Take { indices },
				linear_operands: vec![input],
				linear_results: results,
				results: vec![],
				order: None,
				span,
			});
		}
		self.current.insert(key, current);
		Ok(old)
	}
}

impl<R> View<'_, R> {
	// The compiler owns the correspondence between parameters and actual
	// execution bits. The language checks SSA validity and source coverage.
	pub(super) fn selection(
		&self,
		window: &Window,
		budget: &mut Budget,
	) -> Result<(BTreeSet<Wire>, BTreeMap<Wire, usize>)> {
		if window.positions.is_empty() || !window.positions.is_sorted_by(|a, b| a < b) {
			return Err(Error::InvalidId.into());
		}
		let mut selected = BTreeSet::new();
		let mut parameters = BTreeMap::new();
		for &index in &window.positions {
			let gate = self.gate(index).ok_or(Error::InvalidId)?;
			budget.charge(gate.wires.len(), 128)?;
			selected.extend(gate.wires.iter().copied());
			budget.charge(gate.arguments.len(), 128)?;
			parameters.extend(
				gate.arguments
					.iter()
					.copied()
					.zip(gate.parameters.iter().copied()),
			);
		}
		let mut order = BTreeMap::new();
		if let Some(interface) = &window.interface {
			budget.charge(interface.len(), 128)?;
			for (index, &wire) in interface.iter().enumerate() {
				if !selected.contains(&wire) || order.insert(wire, index).is_some() {
					return Err(Error::InvalidId.into());
				}
			}
			if order.len() != selected.len() {
				return Err(Error::InvalidId.into());
			}
		}

		if let Replacement::Gates(gates) = &window.replacement {
			for gate in gates {
				budget.charge(gate.wires.len(), 384)?;
				budget.charge(gate.controls.len(), 96)?;
				budget.charge(gate.arguments.len(), 64)?;
				if window.positions.binary_search(&gate.origin).is_err()
					|| self
						.gate(gate.origin)
						.is_none_or(|source| source.span != gate.span)
					|| gate.wires.iter().any(|wire| !selected.contains(wire))
					|| gate.arguments.len() != gate.parameters.len()
					|| gate
						.arguments
						.iter()
						.zip(&gate.parameters)
						.any(|(id, bits)| parameters.get(id) != Some(bits))
				{
					return Err(Error::InvalidId.into());
				}
			}
		}
		Ok((selected, order))
	}
}
