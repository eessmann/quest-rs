//! Native preparation and inventory classify a verified position with
//! exactly the same inherited signs. No angles or physical wires are bound.
use crate::{
	GateKind,
	quantum::ControlState,
	ssa::{CoherentInstruction, CoherentOperation as Op, RoutineAngle, RoutineId},
};

#[derive(Clone, Copy, Default)]
pub struct Signs<'a> {
	inherited: &'a [bool],
	explicit: &'a [ControlState],
	selector: Option<bool>,
}

impl<'a> Signs<'a> {
	#[must_use]
	pub const fn new(inherited: &'a [bool], explicit: &'a [ControlState]) -> Self {
		Self {
			inherited,
			explicit,
			selector: None,
		}
	}

	#[must_use]
	pub fn count(self) -> usize {
		self.inherited
			.len()
			.saturating_add(self.explicit.len())
			.saturating_add(usize::from(self.selector.is_some()))
	}

	pub fn values(self) -> impl Iterator<Item = bool> + 'a {
		self.inherited
			.iter()
			.copied()
			.chain(
				self.explicit
					.iter()
					.map(|&state| state == ControlState::One),
			)
			.chain(self.selector)
	}
}

#[derive(Clone, Copy)]
pub struct Child<'a> {
	pub id: RoutineId,
	pub signs: Signs<'a>,
	pub visits: usize,
}

pub enum Step<'a> {
	Gate(GateKind, &'a [RoutineAngle], Signs<'a>),
	Matrix(usize, Signs<'a>),
	Call(Child<'a>),
	Pair([Child<'a>; 2]),
	Skip,
}

#[must_use]
pub fn step<'a>(item: &'a CoherentInstruction, inherited: &'a [bool]) -> Step<'a> {
	if item.modifiers.repeat.get() == 0 {
		return Step::Skip;
	}
	let signs = Signs::new(inherited, &item.modifiers.controls);
	let child = |id, selector| Child {
		id,
		signs: Signs { selector, ..signs },
		visits: 1,
	};
	match &item.operation {
		Op::Fence => Step::Skip,
		Op::Matrix { capture, .. } => Step::Matrix(*capture, signs),
		Op::Gate { gate, angles } => Step::Gate(*gate, angles, signs),
		Op::Call(binding) => Step::Call(child(binding.routine, None)),
		Op::Conjugation { outside, middle } => Step::Pair([
			Child {
				id: outside.routine,
				signs: Signs::default(),
				visits: 2,
			},
			child(middle.routine, None),
		]),
		Op::Select { zero, one, .. } => Step::Pair([
			child(zero.routine, Some(false)),
			child(one.routine, Some(true)),
		]),
	}
}
