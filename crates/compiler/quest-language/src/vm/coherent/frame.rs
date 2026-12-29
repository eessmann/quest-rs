//! Merge phase terms and instructions in either direction. Keep original
//! indices for scalar bindings, even while reversing select arms.
use super::{Op, PreparedCall, Replay};
use crate::ssa::{CoherentBody, CoherentInstruction};
use std::ops::Range;

pub(super) struct Frame {
	pub profile: Option<crate::vm::direct::prepared::ProfileId>,
	instructions: Range<usize>,
	phases: Range<usize>,
	slots: Range<usize>,
	pub controls: Range<usize>,
	adjoint: bool,
	remaining: usize,
	part: usize,
}

pub(super) struct Site<'a> {
	pub index: usize,
	pub item: &'a CoherentInstruction,
	pub operands: &'a [usize],
	pub adjoint: bool,
}

pub(super) enum Event<'a> {
	Phase { index: usize, adjoint: bool },
	Leaf(Site<'a>),
	Child(Site<'a>, Child),
}

#[derive(Clone, Copy)]
pub(super) enum Child {
	Call,
	Outside,
	Middle,
	Arm { selector: usize, positive: bool },
}
impl Child {
	pub const fn ordinal(self) -> usize {
		match self {
			Self::Call
			| Self::Outside
			| Self::Arm {
				positive: false, ..
			} => 0,
			Self::Middle | Self::Arm { positive: true, .. } => 1,
		}
	}
}

impl Frame {
	pub const fn new<'a>(
		replay: &Replay<'_, 'a>,
		slots: &'a [usize],
		controls: Range<usize>,
		prepared: Option<PreparedCall<'a>>,
		adjoint: bool,
	) -> Self {
		let body = replay.body();
		Self {
			profile: match prepared {
				Some(edge) => Some(edge.profile()),
				None => None,
			},
			instructions: 0..body.instructions.len(),
			phases: 0..body.phase.len(),
			slots: 0..slots.len(),
			controls,
			adjoint,
			remaining: 0,
			part: 0,
		}
	}

	fn phase<'a>(&mut self, body: &'a CoherentBody) -> Option<Event<'a>> {
		let (index, position) = if self.adjoint {
			(self.phases.clone().next_back()?, self.instructions.end)
		} else {
			(self.phases.clone().next()?, self.instructions.start)
		};
		let term = body.phase.get(index)?;
		if term.before_instruction != position {
			return None;
		}
		if self.adjoint {
			self.phases.next_back();
		} else {
			self.phases.next();
		}
		Some(Event::Phase {
			index,
			adjoint: self.adjoint ^ term.adjoint,
		})
	}

	pub fn next<'a>(&mut self, replay: &Replay<'_, 'a>) -> Result<Option<Event<'a>>, &'static str> {
		loop {
			let body = replay.body();
			if self.remaining == 0
				&& !self.phases.is_empty()
				&& let Some(phase) = self.phase(body)
			{
				return Ok(Some(phase));
			}
			let index = if self.adjoint {
				self.instructions.clone().next_back()
			} else {
				self.instructions.clone().next()
			};
			let Some(index) = index else { return Ok(None) };
			let item = body.instructions.get(index).ok_or("instruction index")?;
			let n = item.linear_operands.len();
			let slots = replay
				.wire_slots()
				.1
				.get(self.slots.clone())
				.ok_or("slot range")?;
			let operands = if self.adjoint {
				let start = slots.len().checked_sub(n).ok_or("operand suffix")?;
				slots.get(start..).ok_or("operand suffix")?
			} else {
				slots.get(..n).ok_or("operand prefix")?
			};
			let event = if self.remaining != 0 || replay.has_work(index)? {
				Some(self.visit(Site {
					index,
					item,
					operands,
					adjoint: self.adjoint ^ item.modifiers.adjoint,
				})?)
			} else {
				None
			};
			if self.remaining == 0 {
				if self.adjoint {
					self.instructions.next_back();
					self.slots.end = self.slots.end.saturating_sub(n);
				} else {
					self.instructions.next();
					self.slots.start = self.slots.start.saturating_add(n);
				}
			}
			if event.is_some() {
				return Ok(event);
			}
		}
	}

	// A repeated instruction resumes here after each child. A leaf can
	// dispatch all its repetitions while the same request is borrowed.
	const fn visit<'a>(&mut self, mut site: Site<'a>) -> Result<Event<'a>, &'static str> {
		let (child, parts) = match site.item.operation {
			Op::Gate { .. } | Op::Matrix { .. } => return Ok(Event::Leaf(site)),
			Op::Fence => return Err("fence has no dispatch"),
			Op::Call(_) => (Child::Call, 1),
			Op::Select { selector, .. } => {
				let positive = site.adjoint ^ (self.part == 1);
				(Child::Arm { selector, positive }, 2)
			}
			Op::Conjugation { .. } if self.part == 1 => (Child::Middle, 3),
			Op::Conjugation { .. } => {
				site.adjoint = self.part == 2;
				(Child::Outside, 3)
			}
		};
		if self.remaining == 0 {
			self.remaining = site.item.modifiers.repeat.get();
		}
		self.part = self.part.saturating_add(1);
		if self.part == parts {
			self.part = 0;
			self.remaining = self.remaining.saturating_sub(1);
		}
		Ok(Event::Child(site, child))
	}
}
