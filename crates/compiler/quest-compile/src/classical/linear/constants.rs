//! Sparse-style monotone constant lattice with executable-edge joins.
use super::{Budget, OptimizationLimits, Program, SemanticError, scalar_equal};
use quest_language::{
	classical::ScalarValue,
	ssa::{
		Terminator, ValueId,
		linear::{Instruction, InstructionKind as K},
	},
};
use std::collections::{BTreeMap, BTreeSet};
#[derive(Clone, Copy)]
pub(super) enum State {
	Unknown,
	Constant(ScalarValue),
	Varying,
}
impl State {
	fn merged(self, other: Self) -> Self {
		match (self, other) {
			(Self::Varying, _) | (_, Self::Varying) => Self::Varying,
			(Self::Unknown, state) | (state, Self::Unknown) => state,
			(Self::Constant(left), Self::Constant(right)) if scalar_equal(left, right) => {
				Self::Constant(left)
			}
			_ => Self::Varying,
		}
	}
	fn same(self, other: Self) -> bool {
		match (self, other) {
			(Self::Unknown, Self::Unknown) | (Self::Varying, Self::Varying) => true,
			(Self::Constant(left), Self::Constant(right)) => scalar_equal(left, right),
			_ => false,
		}
	}
}
pub(super) type Lattice = BTreeMap<ValueId, State>;
fn merge(states: &mut Lattice, id: ValueId, new: State) -> bool {
	let old = states.get(&id).copied().unwrap_or(State::Unknown);
	let new = old.merged(new);
	states.insert(id, new);
	!old.same(new)
}
pub(super) fn analyze(
	program: &Program,
	limits: OptimizationLimits,
	budget: &mut Budget,
) -> Result<(Lattice, usize), SemanticError> {
	let mut states = Lattice::new();
	let mut reachable = program
		.regions
		.iter()
		.map(|region| region.entry)
		.collect::<BTreeSet<_>>();
	for round in 0..limits.rounds {
		budget.tick()?;
		let mut changed = false;
		for block in &program.blocks {
			budget.tick()?;
			if !reachable.contains(&block.id) {
				continue;
			}
			for item in &block.instructions {
				budget.tick()?;
				let value = evaluate(item, &states);
				for result in &item.results {
					changed |= merge(&mut states, result.id, value);
				}
			}
			if let Some(term) = &block.terminator {
				for edge in selected_edges(term, &states) {
					budget.tick()?;
					changed |= reachable.insert(edge.target);
					let target = program.blocks.get(edge.target.index()).ok_or_else(|| {
						SemanticError::invalid("constant analysis target missing")
					})?;
					for (value, argument) in edge.arguments.iter().zip(&target.arguments) {
						budget.tick()?;
						let state = states.get(value).copied().unwrap_or(State::Unknown);
						changed |= merge(&mut states, argument.id, state);
					}
				}
			}
		}

		if !changed {
			return Ok((states, round.saturating_add(1)));
		}
	}
	Err(SemanticError::limit(
		quest_language::diagnostic::ResourceKind::OptimizationRounds,
		limits.rounds.saturating_add(1),
		limits.rounds,
		"constant analysis round budget exceeded",
	))
}
fn selected_edges<'a>(
	term: &'a Terminator,
	states: &Lattice,
) -> Vec<&'a quest_language::ssa::Edge> {
	match term {
		Terminator::Branch {
			condition,
			then_edge,
			else_edge,
		} => match states.get(condition).copied().unwrap_or(State::Unknown) {
			State::Constant(value) => value.to_bool().map_or_else(
				|_| vec![then_edge, else_edge],
				|value| vec![if value { then_edge } else { else_edge }],
			),
			State::Unknown => Vec::new(),
			State::Varying => vec![then_edge, else_edge],
		},
		_ => term.edges(),
	}
}
fn evaluate(item: &Instruction, states: &Lattice) -> State {
	if let K::Constant(value) = item.kind {
		return State::Constant(value);
	}
	if !matches!(
		item.kind,
		K::Unary { .. }
			| K::Binary { .. }
			| K::Cast { .. }
			| K::GateParameter { .. }
			| K::Builtin { .. }
	) {
		return State::Varying;
	}
	let mut values = Vec::new();
	for id in item.kind.operands() {
		match states.get(&id).copied().unwrap_or(State::Unknown) {
			State::Unknown => return State::Unknown,
			State::Varying => return State::Varying,
			State::Constant(value) => values.push(value),
		}
	}
	let result = match (&item.kind, values.as_slice()) {
		(K::Unary { operator, .. }, [value]) => value.unary(*operator),
		(K::Binary { operator, .. }, [left, right]) => left.binary(*operator, right),
		(K::Cast { ty, .. }, [value]) => value.cast(*ty),
		(K::GateParameter { .. }, [value]) => value.to_f64().and_then(|value| {
			ScalarValue::floating(quest_language::classical::FloatWidth::F64, value)
		}),
		(K::Builtin { name, .. }, values) => ScalarValue::function(name, values),
		_ => return State::Varying,
	};
	// A failed evaluation remains an instruction, preserving the first classical failure.
	result.map_or(State::Varying, State::Constant)
}
pub(super) fn apply(
	program: &mut Program,
	states: &Lattice,
	protected: &BTreeSet<ValueId>,
	budget: &mut Budget,
) -> Result<(usize, usize), SemanticError> {
	let mut folded = 0usize;
	let mut simplified = 0usize;

	for block in &mut program.blocks {
		for item in &mut block.instructions {
			budget.tick()?;
			if let [result] = item.results.as_slice()
				&& !protected.contains(&result.id)
				&& item.kind.effect() == quest_language::ssa::Effect::Pure
				&& !matches!(item.kind, K::Constant(_))
				&& let Some(State::Constant(value)) = states.get(&result.id)
			{
				item.kind = K::Constant(*value);
				item.order = None;
				folded = folded.saturating_add(1);
			}
		}
		if let Some(Terminator::Branch {
			condition,
			then_edge,
			else_edge,
		}) = &block.terminator
			&& let Some(State::Constant(value)) = states.get(condition)
			&& let Ok(condition) = value.to_bool()
		{
			block.terminator = Some(Terminator::Jump(if condition {
				then_edge.clone()
			} else {
				else_edge.clone()
			}));
			simplified = simplified.saturating_add(1);
		}
	}
	Ok((folded, simplified))
}

// Folding a bad index or merging two dynamically equal reference paths
// can turn a run-time failure into a static rejection. Group uses by slot,
// axis and normalized position. Unknown positions may be merged by CSE,
// while distinct known positions can still fold independently.
pub(super) fn deferred(program: &Program, states: &Lattice) -> BTreeSet<ValueId> {
	use quest_language::{
		classical::ScalarType,
		ssa::{AccessMode, Type},
	};
	let mut protected = BTreeSet::new();
	for item in program.blocks.iter().flat_map(|b| &b.instructions) {
		let accesses = item.kind.accesses();
		let mut groups = BTreeMap::<_, (Vec<ValueId>, bool)>::new();
		for access in &accesses {
			let Some(slot) = program.slots.get(access.place.slot.index()) else {
				continue;
			};
			for (axis, &id) in access.place.indices.iter().enumerate() {
				let position = if let Some(State::Constant(value)) = states.get(&id) {
					let width = match &slot.ty {
						Type::Array { dimensions, .. } => dimensions.get(axis).copied(),
						Type::Scalar(ScalarType::Bit(width)) if axis == 0 => {
							Some(usize::from(width.value()))
						}
						_ => None,
					};
					let Some(position) = width.and_then(|n| value.to_index(n).ok()) else {
						protected.insert(id);
						continue;
					};
					Some(position)
				} else {
					None
				};
				if accesses.len() > 1 {
					let (ids, write) = groups.entry((slot.id, axis, position)).or_default();
					ids.push(id);
					*write |= access.mode == AccessMode::Write;
				}
			}
		}
		for (ids, write) in groups.into_values() {
			if write && ids.len() > 1 {
				protected.extend(ids);
			}
		}
	}
	crate::classical::indices::dependencies(program, protected)
}
