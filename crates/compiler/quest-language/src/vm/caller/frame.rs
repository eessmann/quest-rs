//! A source gate interleaves scalar ranges and quantum sites. Constructed
//! bodies instead bind a scalar prologue, then merge phases with sites.
use super::{Instruction, Result, RuntimeCause};
use crate::{
	SourceSpan,
	ssa::{
		CoherentBody, CoherentInstruction, CoherentOperation as Op, PhaseTerm, RoutineBody,
		RoutineId, RoutineProgram,
		bindings::{Action, BlockSource},
	},
};

pub(super) struct Frame<'a> {
	pub id: RoutineId,
	pub source: Option<&'a BlockSource>,
	pub body: &'a CoherentBody,
	pub instructions: &'a [Instruction],
	pub dispatches: usize,
	pub repeat: usize,
	pub twice: bool,
	block: usize,
	pub current: Option<usize>,
	pub span: Option<SourceSpan>,
	next: usize,
	scalar: usize,
	phase: usize,
	child: usize,
}

pub(super) enum Event<'a> {
	Source(&'a [Instruction], &'a Action),
	NextBlock,
	Scalar(&'a Instruction),
	Phase(&'a PhaseTerm),
	Operation(&'a CoherentInstruction, usize),
	Return,
}

impl<'a> Frame<'a> {
	pub fn new<E>(
		table: &'a RoutineProgram,
		id: RoutineId,
		repeat: usize,
		twice: bool,
	) -> Result<Self, E> {
		let Some(RoutineBody::Coherent(body)) = table.routine(id).map(|r| &r.body) else {
			return Err(RuntimeCause::InvalidVerifiedProgram(
				"expected coherent routine",
			));
		};
		let source = body
			.bindings
			.and_then(|block| table.source.get(block.index()))
			.and_then(Option::as_ref);
		let instructions = body
			.bindings
			.and_then(|block| table.blocks.get(block.index()))
			.map_or(&[][..], |block| block.instructions.as_slice());
		Ok(Self {
			id,
			source,
			body,
			instructions,
			block: 0,
			next: 0,
			current: None,
			span: None,
			dispatches: 0,
			repeat,
			twice,
			scalar: 0,
			phase: 0,
			child: 0,
		})
	}
	pub fn block_index(&self) -> Option<usize> {
		self.source.map_or_else(
			|| self.body.bindings.map(crate::ssa::BlockId::index),
			|source| source.path.get(self.block).map(|block| block.index),
		)
	}

	pub fn next<E>(&mut self) -> Result<Event<'a>, E> {
		self.current = None;
		self.span = None;
		if let Some(source) = self.source {
			let block = source
				.path
				.get(self.block)
				.ok_or(RuntimeCause::InvalidVerifiedProgram("missing binding path"))?;
			let Some(step) = block.steps.get(self.next) else {
				return Ok(if block.next.is_some() {
					Event::NextBlock
				} else {
					Event::Return
				});
			};
			self.current = Some(step.instruction);
			self.span = step.span;
			self.next = self.next.saturating_add(1);
			let items = self
				.instructions
				.get(step.scalars.clone())
				.ok_or(RuntimeCause::InvalidVerifiedProgram("scalar range"))?;
			return Ok(Event::Source(items, &step.action));
		}
		if let Some(item) = self.instructions.get(self.scalar) {
			self.current = Some(self.scalar);
			self.span = item.span;
			self.scalar = self.scalar.saturating_add(1);
			return Ok(Event::Scalar(item));
		}
		if let Some(term) = self
			.body
			.phase
			.get(self.phase)
			.filter(|term| term.before_instruction == self.next)
		{
			self.span = term.span;
			self.phase = self.phase.saturating_add(1);
			return Ok(Event::Phase(term));
		}
		let Some(item) = self.body.instructions.get(self.next) else {
			return Ok(Event::Return);
		};
		self.span = item.span;
		let child = self.child;
		if child == 0 && matches!(&item.operation, Op::Conjugation { .. } | Op::Select { .. }) {
			self.child = 1;
		} else {
			self.next = self.next.saturating_add(1);
			self.child = 0;
		}
		Ok(Event::Operation(item, child))
	}
	pub const fn advance(&mut self) {
		self.block = self.block.saturating_add(1);
		self.next = 0;
	}
}
