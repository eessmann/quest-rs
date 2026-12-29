//! Discover coherent profiles in decreasing verified call depth. Every
//! caller precedes its callees, so a pending key has all its uses by the
//! time we visit it and can then be dropped. No recursion or path list.
#[cfg_attr(
	not(test),
	expect(
		dead_code,
		reason = "closed admission awaits the coordinated consuming boundary"
	)
)]
mod closed;
pub(super) mod finite;
use super::{
	DispatchId, K, Position, PublicationId, RuntimeCause, RuntimeError, VerifiedRoutineProgram,
};
use crate::vm::prepared::Site as GateSite;
use crate::{
	GateKind, NumericalOperator, QuantumPayload,
	quantum::GateAction,
	routine::inspect::profile::{self, Signs},
	ssa::{LinearType, PowerFactor, Repetition, RoutineAngle, RoutineBody, RoutineId},
};
use finite::ProfileOperation;
use std::{cmp::Reverse, collections::BTreeMap, convert::Infallible};

type Result<T> = std::result::Result<T, RuntimeError<Infallible>>;
type Key = (Reverse<usize>, RoutineId, Vec<bool>);
type Matrices = BTreeMap<(usize, Vec<bool>), NumericalOperator>;

#[derive(Debug, Clone, Copy)]
pub(in crate::vm) struct ProfileId(usize);

#[derive(Debug)]
enum Site {
	Displaced,
	Builtin { width: usize },
	Call(ProfileId),
}

#[derive(Debug)]
enum Step {
	Gate,
	Constant(usize),
	Call(ProfileId),
	Pair([ProfileId; 2]),
	Other,
}

#[derive(Debug)]
struct Profile {
	width: usize,
	// Instruction positions followed by phase positions. The walker always
	// addresses the original slot, including under adjoint traversal.
	steps: Vec<Step>,
}

#[derive(Debug, Default)]
pub(super) struct Profiles {
	sites: Vec<(Position, Site)>,
	rows: Vec<Profile>,
	matrices: Matrices,
	pub actions: Vec<GateAction>,
}

impl Profiles {
	pub(super) const fn profile_count(&self) -> usize {
		self.rows.len()
	}

	pub(super) fn matrices(
		&self,
	) -> impl ExactSizeIterator<Item = (usize, &NumericalOperator, &[bool])> {
		self.matrices
			.iter()
			.map(|((capture, signs), matrix)| (*capture, matrix, signs.as_slice()))
	}

	pub(super) fn binding(&self, row: usize, index: usize) -> super::GateBinding {
		self.constant(row, index)
			.map_or(super::GateBinding::Dynamic, super::GateBinding::Constant)
	}

	fn constant(&self, row: usize, index: usize) -> Option<usize> {
		match self.rows.get(row)?.steps.get(index)? {
			Step::Constant(action) => Some(*action),
			_ => None,
		}
	}

	fn site(&self, position: Position) -> Option<&Site> {
		let index = self.sites.binary_search_by_key(&position, |s| s.0).ok()?;
		Some(&self.sites.get(index)?.1)
	}

	pub(super) fn displaced(&self, position: Position) -> bool {
		matches!(self.site(position), Some(Site::Displaced))
	}

	pub fn call(&self, publication: PublicationId, position: Position) -> Option<PreparedCall<'_>> {
		let &Site::Call(id) = self.site(position)? else {
			return None;
		};
		Some(PreparedCall {
			publication,
			rows: &self.rows,
			id,
		})
	}

	pub fn builtin(&self, position: Position) -> Option<GateSite> {
		let Site::Builtin { .. } = self.site(position)? else {
			return None;
		};
		Some(GateSite::Procedure(position.0.index(), position.1))
	}

	fn occurrences(&self) -> impl Iterator<Item = (GateSite, usize)> {
		let builtins = self
			.sites
			.iter()
			.filter_map(|&(position, ref site)| match *site {
				Site::Builtin { width } => {
					Some((GateSite::Procedure(position.0.index(), position.1), width))
				}
				Site::Call(_) | Site::Displaced => None,
			});
		builtins.chain(self.rows.iter().enumerate().flat_map(|(id, row)| {
			row.steps
				.iter()
				.enumerate()
				.filter_map(move |(index, step)| {
					matches!(step, Step::Gate | Step::Constant(_))
						.then_some((GateSite::Coherent(id, index), row.width))
				})
		}))
	}

	pub fn count(&self) -> usize {
		self.occurrences().count()
	}

	pub fn gates(&self, publication: PublicationId) -> impl Iterator<Item = DispatchId> {
		self.occurrences().flat_map(move |(site, width)| {
			(0..width).map(move |lane| publication.dispatch(site, lane))
		})
	}
}

/// One copy per active frame. A child follows a prepared edge without
/// looking up the current controls or caching any actual arguments.
#[derive(Clone, Copy)]
pub(in crate::vm) struct PreparedCall<'a> {
	publication: PublicationId,
	rows: &'a [Profile],
	id: ProfileId,
}

impl PreparedCall<'_> {
	pub(in crate::vm) const fn profile(self) -> ProfileId {
		self.id
	}
	pub(in crate::vm) const fn at(self, id: ProfileId) -> Self {
		Self { id, ..self }
	}

	pub(in crate::vm) const fn lane(self, index: usize, lane: usize) -> DispatchId {
		self.publication
			.dispatch(GateSite::Coherent(self.id.0, index), lane)
	}

	pub(in crate::vm) fn child(
		self,
		index: usize,
		ordinal: usize,
	) -> std::result::Result<Self, &'static str> {
		let step = self
			.rows
			.get(self.id.0)
			.and_then(|row| row.steps.get(index));
		let id = match step {
			Some(Step::Call(id)) if ordinal == 0 => *id,
			Some(Step::Pair(children)) => *children.get(ordinal).ok_or("profile arm")?,
			_ => return Err("coherent profile edge"),
		};
		Ok(Self { id, ..self })
	}
}

fn storage() -> RuntimeError<Infallible> {
	RuntimeError::bare(RuntimeCause::StorageLimit)
}

fn invalid() -> RuntimeError<Infallible> {
	RuntimeError::bare(RuntimeCause::InvalidVerifiedProgram("profile reference"))
}

fn allocation(_: std::collections::TryReserveError) -> RuntimeError<Infallible> {
	RuntimeError::bare(RuntimeCause::Allocation)
}

// As in the verification storage model, reserve a full root, then one
// node per five keys. A full internal node includes twelve child pointers.
fn tree<T>(count: usize) -> Result<usize> {
	if count == 0 {
		return Ok(0);
	}
	let node = size_of::<[T; 11]>()
		.checked_add(size_of::<[usize; 16]>())
		.ok_or_else(storage)?;
	node.checked_mul((count / 5).saturating_add(1))
		.ok_or_else(storage)
}

fn growth<T>(count: usize) -> Result<usize> {
	tree::<T>(count.checked_add(1).ok_or_else(storage)?)?
		.checked_sub(tree::<T>(count)?)
		.ok_or_else(storage)
}

struct Budget {
	// Only the retained publication overlaps with specialization and run
	// scratch. The temporary queue and growing vectors obey the peak limit.
	retained_limit: usize,
	// A drained BTreeMap may keep its root. Reserve its high-water mark
	// until the queue drops, plus the live signs including the active key.
	pending: usize,
	live: usize,
	retained: usize,
	limit: usize,
	peak: std::cell::Cell<usize>,
	// Structured entry specialization is optional. A finite ledger
	// reserves each snapshot's own expression scratch at discovery.
	expression: Option<usize>,
}

impl Budget {
	const fn new(retained_limit: usize, limit: usize) -> Self {
		Self {
			retained_limit,
			pending: 0,
			live: 0,
			retained: 0,
			limit,
			peak: std::cell::Cell::new(0),
			expression: None,
		}
	}

	fn admit(&self, extra: usize) -> Result<()> {
		self.live
			.checked_add(self.pending)
			.and_then(|n| n.checked_add(self.retained))
			.and_then(|n| n.checked_add(extra))
			.filter(|&n| n <= self.limit)
			.map(|n| self.peak.set(self.peak.get().max(n)))
			.ok_or_else(storage)
	}

	fn retain(&mut self, extra: usize) -> Result<()> {
		self.admit(extra)?;
		self.retained = self
			.retained
			.checked_add(extra)
			.filter(|&n| n <= self.retained_limit)
			.ok_or_else(storage)?;
		Ok(())
	}

	fn reserve<T>(&mut self, count: usize) -> Result<Vec<T>> {
		self.retain(count.checked_mul(size_of::<T>()).ok_or_else(storage)?)?;
		let mut result = Vec::new();
		result.try_reserve_exact(count).map_err(allocation)?;
		Ok(result)
	}

	// Account for both allocations during a doubling. Each table grows
	// only when the next distinct profile or caller position is needed.
	fn grow<T>(&mut self, table: &[T]) -> Result<usize> {
		let more = table.len().max(1);
		let bytes = more.checked_mul(size_of::<T>()).ok_or_else(storage)?;
		self.admit(bytes.checked_add(size_of_val(table)).ok_or_else(storage)?)?;
		self.retain(bytes)?;
		Ok(more)
	}

	fn signs(&self, signs: Signs<'_>) -> Result<Vec<bool>> {
		let count = signs.count();
		self.admit(count)?;
		let mut result = Vec::new();
		result.try_reserve_exact(count).map_err(allocation)?;
		result.extend(signs.values());
		Ok(result)
	}
}

// Counts live only in the pending queue. They can overflow independently
// of the storage required to prepare a profile. CFG sites have dynamic
// multiplicity and use only the lane width.
type Pending = (ProfileId, Option<usize>);

struct Walk<'a> {
	program: &'a VerifiedRoutineProgram,
	pending: BTreeMap<Key, Pending>,
	profiles: Profiles,
	budget: Budget,
}

impl<'a> Walk<'a> {
	fn new(program: &'a VerifiedRoutineProgram, budget: Budget) -> Self {
		Self {
			program,
			pending: BTreeMap::new(),
			profiles: Profiles::default(),
			budget,
		}
	}
	fn drain(
		&mut self,
		mut observe: impl FnMut(ProfileOperation<'_>, Option<usize>),
	) -> Result<()> {
		// The queue orders all profiles of a definition consecutively.
		let mut previous = None;
		self.drain_with(|walk, id, routine, signs, visits| {
			let shared = previous
				.filter(|&(last, _)| last == routine)
				.map(|(_, id)| id);
			walk.visit(id, routine, signs, shared, visits, &mut observe)?;
			previous = Some((routine, id));
			Ok(())
		})
	}

	// Callers have strictly greater verified depth than their children.
	// Pop only after all incoming active widths have been combined.
	fn drain_with(
		&mut self,
		mut visit: impl FnMut(&mut Self, ProfileId, RoutineId, &[bool], Option<usize>) -> Result<()>,
	) -> Result<()> {
		while let Some(((_, routine, signs), (id, visits))) = self.pending.pop_first() {
			visit(self, id, routine, &signs, visits)?;
			self.budget.live = self
				.budget
				.live
				.checked_sub(signs.capacity())
				.ok_or_else(storage)?;
		}

		Ok(())
	}

	fn include(
		&mut self,
		routine: RoutineId,
		signs: Vec<bool>,
		width: usize,
		visits: Option<usize>,
	) -> Result<ProfileId> {
		let depth = self.program.call_frames(routine).ok_or_else(invalid)?;
		let key = (Reverse(depth), routine, signs);
		let rows = &mut self.profiles.rows;
		if let Some((id, total)) = self.pending.get_mut(&key) {
			*total = total.zip(visits).and_then(|(a, b)| a.checked_add(b));
			let id = *id;
			let row = rows.get_mut(id.0).ok_or_else(invalid)?;
			row.width = row.width.max(width);
			return Ok(id);
		}
		self.reserve_key(&key)?;
		let rows = &mut self.profiles.rows;
		if rows.len() == rows.capacity() {
			let more = self.budget.grow(rows)?;
			rows.try_reserve_exact(more).map_err(allocation)?;
		}
		let id = ProfileId(rows.len());
		rows.push(Profile {
			width,
			steps: Vec::new(),
		});
		self.pending.insert(key, (id, visits));
		Ok(id)
	}

	fn reserve_key(&mut self, key: &Key) -> Result<()> {
		let count = self.pending.len().checked_add(1).ok_or_else(storage)?;
		self.budget.pending = self.budget.pending.max(tree::<(Key, Pending)>(count)?);
		let extra = key.2.capacity();
		self.budget.admit(extra)?;
		self.budget.live = self.budget.live.checked_add(extra).ok_or_else(storage)?;
		Ok(())
	}

	fn matrix(&mut self, capture: usize, signs: Vec<bool>) -> Result<&'a NumericalOperator> {
		let key = (capture, signs);
		let matrices = &mut self.profiles.matrices;
		let Some(QuantumPayload::Matrix { matrix, .. }) =
			self.program.captures().quantum.get(&capture)
		else {
			return Err(invalid());
		};
		if matrices.contains_key(&key) {
			return Ok(matrix);
		}
		let extra = growth::<((usize, Vec<bool>), NumericalOperator)>(matrices.len())?
			.checked_add(key.1.capacity())
			.ok_or_else(storage)?;
		self.budget.retain(extra)?;
		matrices.insert(key, matrix.clone());
		Ok(matrix)
	}

	// Locations and controls are always supplied at the call. A resolved
	// action is independent of them and can be shared by every profile.
	fn gate(
		&mut self,
		previous: Option<ProfileId>,
		index: usize,
		gate: GateKind,
		angles: &[RoutineAngle],
	) -> Result<Step> {
		if let Some(id) = previous {
			return Ok(self
				.profiles
				.constant(id.0, index)
				.map_or(Step::Gate, Step::Constant));
		}
		let mut parameters = [0.; 3];
		let values = parameters.get_mut(..angles.len()).ok_or_else(invalid)?;
		for (slot, angle) in values.iter_mut().zip(angles) {
			*slot = match angle {
				RoutineAngle::Value(_) => return Ok(Step::Gate),
				RoutineAngle::Bound { radians, .. } => *radians,
				RoutineAngle::Expression(expression) => {
					// Exact binding needs the caller's expression scratch.
					// Discovery may overlap it only with enough headroom.
					// Any unresolved work stays at the normal caller check.
					if expression.is_exact() {
						if let Some(scratch) = self.budget.expression {
							self.budget.admit(scratch)?;
						} else {
							let scratch =
								self.budget.limit.saturating_sub(self.budget.retained_limit);
							if self.budget.admit(scratch).is_err() {
								return Ok(Step::Gate);
							}
						}
					}
					let Ok((value, _)) = expression.bind_target(&|_| None) else {
						return Ok(Step::Gate);
					};
					value
				}
			};
		}
		let action = GateAction::from_kind(gate, values).map_err(|_| invalid())?;
		let actions = &mut self.profiles.actions;
		if actions.len() == actions.capacity() {
			let more = self.budget.grow(actions)?;
			actions.try_reserve_exact(more).map_err(allocation)?;
		}
		let index = actions.len();
		actions.push(action);
		Ok(Step::Constant(index))
	}

	fn visit(
		&mut self,
		id: ProfileId,
		routine: RoutineId,
		inherited: &[bool],
		previous: Option<ProfileId>,
		visits: Option<usize>,
		observe: &mut impl FnMut(ProfileOperation<'_>, Option<usize>),
	) -> Result<()> {
		let definition = self
			.program
			.program()
			.routine(routine)
			.ok_or_else(invalid)?;
		let RoutineBody::Coherent(body) = &definition.body else {
			return Err(invalid());
		};
		let width = self.profiles.rows.get(id.0).ok_or_else(invalid)?.width;
		let count = body
			.instructions
			.len()
			.checked_add(body.phase.len())
			.ok_or_else(storage)?;
		let mut steps = self.budget.reserve(count)?;
		for (request, repeat) in operations(body, inherited) {
			use profile::Step as Request;
			let count = visits.and_then(|n| n.checked_mul(repeat));
			let child = |walk: &mut Self, edge: profile::Child<'_>| {
				let total = count.and_then(|n| n.checked_mul(edge.visits));
				walk.include(edge.id, walk.budget.signs(edge.signs)?, width, total)
			};
			steps.push(match request {
				Request::Matrix(capture, signs) => {
					let matrix = self.matrix(capture, self.budget.signs(signs)?)?;
					observe(ProfileOperation::Matrix(matrix, signs), count);
					Step::Other
				}
				Request::Call(edge) => Step::Call(child(self, edge)?),
				Request::Pair([first, second]) => {
					Step::Pair([child(self, first)?, child(self, second)?])
				}
				Request::Gate(gate, angles, signs) => {
					observe(ProfileOperation::Gate(gate, signs), count);
					self.gate(previous, steps.len(), gate, angles)?
				}
				Request::Skip => Step::Other,
			});
		}
		self.profiles.rows.get_mut(id.0).ok_or_else(invalid)?.steps = steps;
		Ok(())
	}
}

// The dispatch ID addresses this exact order. Even a skipped phase
// keeps its place, so the next phase never acquires the wrong lane.
fn operations<'a>(
	body: &'a crate::ssa::CoherentBody,
	inherited: &'a [bool],
) -> impl Iterator<Item = (profile::Step<'a>, usize)> {
	body.instructions
		.iter()
		.map(move |item| (profile::step(item, inherited), item.modifiers.repeat.get()))
		.chain(body.phase.iter().map(move |term| {
			let repeat = term.repeat.get();
			let step = if repeat == 0 {
				profile::Step::Skip
			} else {
				profile::Step::Gate(
					GateKind::GlobalPhase,
					std::slice::from_ref(&term.angle),
					Signs::new(inherited, &[]),
				)
			};
			(step, repeat)
		}))
}

fn active(count: &Repetition) -> bool {
	match count {
		Repetition::Fixed(n) => n.get() != 0,
		Repetition::Loop(factors) => !factors.contains(&PowerFactor::Known(0)),
	}
}

// Verification preserves each operand's width on its result, even
// for a checked selection whose actual index isn't available yet.
fn width(item: &super::super::Instruction) -> usize {
	item.linear_results
		.iter()
		.find_map(|v| match v.ty {
			LinearType::Register { width, .. } => Some(width),
			_ => None,
		})
		.unwrap_or(1)
}

pub(super) fn discover(
	program: &VerifiedRoutineProgram,
	base: usize,
	retained_limit: usize,
	limit: usize,
	projection: Option<&super::Projection<'_>>,
) -> Result<(Profiles, usize, usize)> {
	let table = program.program();
	let mut walk = Walk::new(program, Budget::new(retained_limit, limit));
	walk.budget.retain(base)?;
	let mut candidates = 0usize;
	for block in program.reachable_blocks() {
		for (index, item) in block.instructions.iter().enumerate() {
			let site = match &item.kind {
				K::Gate { .. } if projection.is_some_and(|keep| !keep(block.id, index)) => {
					// Preserve this decision for specialization and closed admission.
					Site::Displaced
				}
				K::Gate { .. } if block.region == table.entry => {
					candidates = candidates.checked_add(1).ok_or_else(storage)?;
					continue;
				}
				K::Gate { modifiers, .. } if active(&modifiers.repeat) => {
					Site::Builtin { width: width(item) }
				}
				K::Call {
					region, modifiers, ..
				} if active(&modifiers.repeat)
					&& matches!(
						table.routine(*region).ok_or_else(invalid)?.body,
						RoutineBody::Coherent(_)
					) =>
				{
					Site::Call(walk.include(
						*region,
						walk.budget.signs(Signs::new(&[], &modifiers.controls))?,
						width(item),
						None,
					)?)
				}
				K::Payload { capture } => {
					if let QuantumPayload::Matrix { control_states, .. } = program
						.captures()
						.quantum
						.get(capture)
						.ok_or_else(invalid)?
					{
						walk.matrix(
							*capture,
							walk.budget.signs(Signs::new(control_states, &[]))?,
						)?;
					}
					continue;
				}
				_ => continue,
			};
			let sites = &mut walk.profiles.sites;
			if sites.len() == sites.capacity() {
				let more = walk.budget.grow(sites)?;
				sites.try_reserve_exact(more).map_err(allocation)?;
			}
			sites.push(((block.id, index), site));
		}
	}
	walk.drain(|_, _| {})?;
	Ok((walk.profiles, walk.budget.retained, candidates))
}
