//! Keep the sparse scalar index and structural work bits with their
//! publication. Mutable frames and cells can serve any one at a time.
use super::{
	Admitted, Frame, InterpreterLimits, Invocation, Progress, RuntimeCause, RuntimeContext,
	RuntimeError, Scalars, Session, VerifiedRoutineProgram,
	scalars::{self, Value},
};
use crate::{SourceSpan, classical::ScalarValue, ssa::ValueId};

#[derive(Default)]
pub(in crate::vm) struct Layout {
	depth: usize,
	slots: usize,
	values: usize,
	definitions: usize,
	expression: usize,
}

impl Layout {
	pub(in crate::vm) fn new(
		program: &VerifiedRoutineProgram,
		depth: usize,
		limit: usize,
	) -> Option<Self> {
		let table = program.program();
		Some(Self {
			depth: depth.min(table.routines.len()),
			slots: table.slots.len(),
			values: scalars::definitions(table).count(),
			definitions: table.routines.len(),
			expression: scalars::angle_storage(table, limit)?,
		})
	}

	pub(in crate::vm) fn include(&mut self, other: &Self) {
		self.depth = self.depth.max(other.depth);
		self.slots = self.slots.max(other.slots);
		self.values = self.values.max(other.values);
		self.expression = self.expression.max(other.expression);
	}

	pub(in crate::vm) const fn expression(&self) -> usize {
		self.expression
	}
	pub(in crate::vm) fn index_bytes(&self) -> Option<usize> {
		self.values
			.checked_mul(size_of::<ValueId>())?
			.checked_add(self.definitions)
	}
	pub(in crate::vm) fn bytes(&self) -> Option<usize> {
		self.depth
			.checked_mul(const { size_of::<Frame>() + size_of::<RuntimeContext>() })?
			.checked_add(
				self.slots
					.checked_mul(const { size_of::<Option<ScalarValue>>() + size_of::<bool>() })?,
			)?
			.checked_add(self.values.checked_mul(size_of::<Option<Value>>())?)?
			.checked_add(size_of::<SourceSpan>())?
			.checked_add(self.expression)
	}
}

fn reserve<T, E>(n: usize) -> Result<Vec<T>, RuntimeError<E>> {
	let mut v = Vec::new();
	v.try_reserve_exact(n)
		.map_err(|_| RuntimeError::bare(RuntimeCause::Allocation))?;
	Ok(v)
}

pub(in crate::vm) struct Index {
	ids: Vec<ValueId>,
	nonempty: Vec<bool>,
}
impl Index {
	pub(in crate::vm) fn new<E>(
		program: &VerifiedRoutineProgram,
		layout: &Layout,
	) -> Result<Self, RuntimeError<E>> {
		let mut ids = reserve(layout.values)?;
		ids.extend(scalars::definitions(program.program()));
		ids.sort_unstable();
		let mut nonempty = reserve(layout.definitions)?;
		nonempty.resize(layout.definitions, false);
		Ok(Self { ids, nonempty })
	}
}

pub(in crate::vm) struct Storage {
	stack: Vec<Frame>,
	seen: Vec<bool>,
	slots: Vec<Option<ScalarValue>>,
	values: Vec<Option<Value>>,
}
impl Storage {
	pub(in crate::vm) fn new<E>(layout: &Layout) -> Result<Self, RuntimeError<E>> {
		let mut seen = reserve(layout.slots)?;
		seen.resize(layout.slots, false);
		let mut slots = reserve(layout.slots)?;
		slots.resize(layout.slots, None);
		let mut values = reserve(layout.values)?;
		values.resize(layout.values, None);
		Ok(Self {
			stack: reserve(layout.depth)?,
			seen,
			slots,
			values,
		})
	}

	fn session<'b, 'a>(
		&'b mut self,
		program: &'a VerifiedRoutineProgram,
		index: &'b mut Index,
		limits: InterpreterLimits,
	) -> Session<'b, 'a> {
		self.stack.clear();
		let scalars = Scalars {
			program,
			ids: &index.ids,
			slots: &mut self.slots,
			values: &mut self.values,
		};
		Session {
			program,
			limits,
			scalars,
			stack: &mut self.stack,
			seen: &mut self.seen,
			nonempty: &mut index.nonempty,
			steps: 0,
		}
	}

	pub(in crate::vm) fn admit<'b, 'a, E>(
		&'b mut self,
		program: &'a VerifiedRoutineProgram,
		index: &'b mut Index,
		limits: InterpreterLimits,
		call: Invocation<'_>,
		progress: Progress<'_>,
	) -> Result<Admitted<'b, 'a>, RuntimeError<E>> {
		self.session(program, index, limits)
			.admit(call, progress, |_| {})
	}

	pub(in crate::vm) fn restore<'b, 'a>(
		&'b mut self,
		program: &'a VerifiedRoutineProgram,
		index: &'b mut Index,
		call: Invocation<'_>,
		checked: &super::Checked,
	) -> Result<Admitted<'b, 'a>, &'static str> {
		self.session(program, index, checked.limits)
			.restore(call, checked)
	}
}

pub struct Bindings {
	program: VerifiedRoutineProgram,
	limits: InterpreterLimits,
	storage: Storage,
	index: Index,
}
impl Bindings {
	pub fn storage_bytes(
		program: &VerifiedRoutineProgram,
		limits: InterpreterLimits,
	) -> Option<usize> {
		let layout = Layout::new(program, limits.call_frames, limits.storage_bytes)?;
		layout.bytes()?.checked_add(layout.index_bytes()?)
	}
	pub fn new<E>(
		program: &VerifiedRoutineProgram,
		limits: InterpreterLimits,
	) -> Result<Self, RuntimeError<E>> {
		let layout = Layout::new(program, limits.call_frames, limits.storage_bytes)
			.filter(|l| {
				l.bytes()
					.and_then(|n| n.checked_add(l.index_bytes()?))
					.is_some_and(|n| n <= limits.storage_bytes)
			})
			.ok_or_else(|| RuntimeError::bare(RuntimeCause::StorageLimit))?;
		Ok(Self {
			program: program.clone(),
			limits,
			storage: Storage::new(&layout)?,
			index: Index::new(program, &layout)?,
		})
	}
	pub fn admit<E>(
		&mut self,
		call: Invocation<'_>,
		progress: Progress<'_>,
	) -> Result<Admitted<'_, '_>, RuntimeError<E>> {
		self.storage
			.admit(&self.program, &mut self.index, self.limits, call, progress)
	}

	pub(in crate::vm) fn admit_observed<E>(
		&mut self,
		call: Invocation<'_>,
		progress: Progress<'_>,
		observe: impl FnMut(super::AdmissionEvent<'_>),
	) -> Result<Admitted<'_, '_>, RuntimeError<E>> {
		self.storage
			.session(&self.program, &mut self.index, self.limits)
			.admit(call, progress, observe)
	}

	pub(in crate::vm) fn resume(
		&mut self,
		call: Invocation<'_>,
	) -> Result<super::Replay<'_, '_>, &'static str> {
		self.storage
			.session(&self.program, &mut self.index, self.limits)
			.resume(call)
	}
}
