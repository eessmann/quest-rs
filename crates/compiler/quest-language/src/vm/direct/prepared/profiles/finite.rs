//! Group written sites in first-use order. Seed every root of a snapshot
//! before draining its queue so a later root may share an earlier child.
use super::super::GateBinding;
use super::{
	Budget, DispatchId, GateSite, ProfileId, Profiles, PublicationId, Result, Signs, Walk,
	allocation, growth, invalid, storage,
};
use crate::{
	NumericalOperator,
	quantum::{ControlState, GateAction},
	routine::{BoundInvocation, inspect},
	ssa::SnapshotId,
	vm::{InterpreterLimits, QuantumBackend, RuntimeCause, RuntimeError, caller, coherent::finite},
};
use std::{collections::BTreeMap, sync::Arc};

/// The physical shape at a coherent position before the ordered signs
/// leave the discovery queue. Wires and angle values belong to each use.
#[derive(Clone, Copy)]
pub enum ProfileOperation<'a> {
	Gate(crate::GateKind, Signs<'a>),
	Matrix(&'a NumericalOperator, Signs<'a>),
}

/// A prepared site selects its immutable actuals and only their own publication.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FiniteSite {
	id: PublicationId,
	group: usize,
	index: usize,
}
impl FiniteSite {
	/// Ordinal in the enclosing owner's dispatches, never a capture key.
	#[must_use]
	pub const fn publication(self) -> usize {
		self.group
	}
}

/// Proof of the complete caller walk for one immutable finite site.
/// Only a borrow of enclosing error context can outlive admission.
pub struct CheckedSite<'a> {
	site: FiniteSite,
	checked: caller::Checked,
	progress: caller::Progress<'a>,
}
impl CheckedSite<'_> {
	#[must_use]
	pub const fn steps(&self) -> usize {
		self.checked.steps
	}
	#[must_use]
	pub const fn site(&self) -> FiniteSite {
		self.site
	}
}

struct Root {
	call: BoundInvocation,
	site: FiniteSite,
	profile: Option<ProfileId>,
}

/// Borrowed operator requests and lane information for one immutable bank.
#[derive(Clone)]
pub struct FiniteDispatch {
	id: PublicationId,
	profiles: Arc<Profiles>,
}
impl FiniteDispatch {
	pub fn gates(&self) -> impl Iterator<Item = DispatchId> {
		self.profiles.gates(self.id)
	}
	#[must_use]
	pub fn binding(&self, id: DispatchId) -> Option<GateBinding> {
		let GateSite::Coherent(row, index) = id.site(self.id)? else {
			return None;
		};
		Some(self.profiles.binding(row, index))
	}
	#[must_use]
	pub fn constant_actions(&self) -> &[GateAction] {
		&self.profiles.actions
	}
	pub fn matrices(&self) -> impl ExactSizeIterator<Item = (usize, &NumericalOperator, &[bool])> {
		self.profiles.matrices()
	}
}

struct Group {
	dispatch: FiniteDispatch,
	index: caller::Index,
}

pub struct PreparedInvocations {
	roots: Vec<Root>,
	dispatches: Vec<Group>,
	scratch: finite::Storage,
	scratch_bytes: usize,
	matrix: bool,
	retained: usize,
	peak: usize,
}

type Position = (usize, usize);

impl PreparedInvocations {
	/// The enclosing ledger owns the checked snapshots and shared operand
	/// slices. Charge this owner, its site handles, lanes and grouping here.
	/// # Errors
	/// Rejects insufficient storage before allocating or exhausted IDs.
	pub fn new<'a>(
		calls: impl ExactSizeIterator<Item = &'a BoundInvocation>,
		storage_bytes: usize,
	) -> Result<Self> {
		Self::observe(calls, storage_bytes, |_, _| {})
	}

	/// Visit each active position once per profile. The second argument
	/// counts executions across the supplied sites, assuming each is taken
	/// once. None means that this count exceeds usize. An open caller can
	/// still admit the storage and apply its own step limit at run time.
	/// # Errors
	/// As for [`Self::new`]. Discard observations if preparation fails.
	pub fn observe<'a>(
		calls: impl ExactSizeIterator<Item = &'a BoundInvocation>,
		storage_bytes: usize,
		mut observe: impl FnMut(ProfileOperation<'_>, Option<usize>),
	) -> Result<Self> {
		let mut budget = Budget::new(storage_bytes, storage_bytes);
		budget.retain(size_of::<Self>())?;
		let count = calls.len();
		let mut roots = budget.reserve(count)?;
		let mut order = Vec::new();
		budget.live = count
			.checked_mul(size_of::<Position>())
			.ok_or_else(storage)?;
		budget.admit(0)?;
		order.try_reserve_exact(count).map_err(allocation)?;
		let mut groups = BTreeMap::new();
		for call in calls {
			let snapshot = call.symbolic().identity().0;
			let (group, id) = if let Some(group) = groups.get(&snapshot) {
				*group
			} else {
				let group = groups.len();
				budget.pending = budget
					.pending
					.checked_add(growth::<(SnapshotId, (usize, PublicationId))>(group)?)
					.ok_or_else(storage)?;
				budget.admit(0)?;
				let publication = (group, PublicationId::fresh()?);
				groups.insert(snapshot, publication);
				publication
			};
			if roots.len() == count {
				return Err(storage());
			}
			order.push((group, roots.len()));
			roots.push(Root {
				call: call.clone(),
				site: FiniteSite {
					id,
					group,
					index: roots.len(),
				},
				profile: None,
			});
		}
		let publication_count = groups.len();
		drop(groups);
		budget.pending = 0;
		order.sort_unstable();
		let mut dispatches = budget.reserve(publication_count)?;
		let mut layout = finite::Layout::default();
		let mut matrix = false;
		for group in order.chunk_by(|a, b| a.0 == b.0) {
			let (group, part, remaining) = discover(&mut roots, group, budget, &mut observe)?;
			matrix |= !group.dispatch.profiles.matrices.is_empty();
			layout.include(&part);
			budget = remaining;
			dispatches.push(group);
		}
		drop(order);
		budget.live = 0;
		let scratch_bytes = layout.bytes().ok_or_else(storage)?;
		budget.retain(scratch_bytes)?;
		let scratch = finite::Storage::new(&layout)?;
		Ok(Self {
			roots,
			dispatches,
			scratch,
			scratch_bytes,
			matrix,
			retained: budget.retained,
			peak: budget.peak.get(),
		})
	}

	#[must_use]
	pub const fn retained_bytes(&self) -> usize {
		self.retained
	}
	#[must_use]
	pub const fn peak_bytes(&self) -> usize {
		self.peak
	}

	#[must_use]
	pub fn prepared_routine_profiles(&self) -> usize {
		self.dispatches
			.iter()
			.map(|group| group.dispatch.profiles.profile_count())
			.sum()
	}

	pub fn dispatches(&self) -> impl ExactSizeIterator<Item = &FiniteDispatch> {
		self.dispatches.iter().map(|group| &group.dispatch)
	}

	#[must_use]
	pub const fn scratch_bytes(&self) -> usize {
		self.scratch_bytes
	}

	/// Resolve binding failures and the full debit without sending a request.
	/// # Errors
	/// Rejects a stale site, an exhausted limit or the first binding failure.
	pub fn check<'a>(
		&mut self,
		site: FiniteSite,
		progress: caller::Progress<'a>,
		limits: InterpreterLimits,
	) -> Result<CheckedSite<'a>> {
		let scratch_bytes = self.scratch_bytes;
		let (root, group, scratch) = self.lookup(site, progress)?;
		if limits.storage_bytes < scratch_bytes {
			return Err(progress.error(RuntimeCause::StorageLimit));
		}
		let checked = scratch.check(&mut group.index, &root.call, progress, limits)?;
		Ok(CheckedSite {
			site,
			checked,
			progress,
		})
	}

	/// Recompute only values already proved for this exact invocation.
	/// # Errors
	/// Rejects a foreign proof or missing handler and reports backend failures.
	pub fn run_checked<B: QuantumBackend>(
		&mut self,
		site: &CheckedSite<'_>,
		backend: &mut B,
	) -> std::result::Result<usize, RuntimeError<B::Error>> {
		self.replay(
			site.site,
			site.progress,
			finite::Admission::Checked(&site.checked),
			backend,
		)
	}

	/// Replay exactly this site's bound arguments. The step count includes
	/// the enclosing progress but never the optimizer's layout scan.
	/// # Errors
	/// Rejects another preparation's site, unavailable backend support and
	/// exhausted limits. Caller and backend failures preserve progress.
	pub fn run<B: QuantumBackend>(
		&mut self,
		site: FiniteSite,
		progress: caller::Progress<'_>,
		limits: InterpreterLimits,
		backend: &mut B,
	) -> std::result::Result<usize, RuntimeError<B::Error>> {
		if limits.storage_bytes < self.scratch_bytes {
			return Err(progress.error(RuntimeCause::StorageLimit));
		}
		self.replay(site, progress, finite::Admission::Open(limits), backend)
	}

	fn lookup<E>(
		&mut self,
		site: FiniteSite,
		progress: caller::Progress<'_>,
	) -> std::result::Result<(&Root, &mut Group, &mut finite::Storage), RuntimeError<E>> {
		let mismatch = || {
			progress.error(RuntimeCause::InvalidVerifiedProgram(
				"finite dispatch publication mismatch",
			))
		};
		let root = self
			.roots
			.get(site.index)
			.filter(|root| root.site == site)
			.ok_or_else(mismatch)?;
		let group = self.dispatches.get_mut(site.group).ok_or_else(mismatch)?;
		Ok((root, group, &mut self.scratch))
	}

	fn replay<B: QuantumBackend>(
		&mut self,
		site: FiniteSite,
		progress: caller::Progress<'_>,
		admission: finite::Admission<'_>,
		backend: &mut B,
	) -> std::result::Result<usize, RuntimeError<B::Error>> {
		let matrix = self.matrix;
		let (root, group, scratch) = self.lookup(site, progress)?;
		if matrix && B::MATRIX.is_none() {
			return Err(progress.error(RuntimeCause::Unsupported("matrix")));
		}
		let prepared = root.profile.map(|id| super::PreparedCall {
			publication: site.id,
			rows: &group.dispatch.profiles.rows,
			id,
		});
		scratch.run(
			&mut group.index,
			&root.call,
			prepared,
			progress,
			admission,
			backend,
		)
	}

	pub fn sites(&self) -> impl ExactSizeIterator<Item = FiniteSite> {
		self.roots.iter().map(|root| root.site)
	}
}

fn discover(
	roots: &mut [Root],
	order: &[Position],
	mut budget: Budget,
	observe: impl FnMut(ProfileOperation<'_>, Option<usize>),
) -> Result<(Group, finite::Layout, Budget)> {
	let (owner, id) = {
		let first = roots
			.get(order.first().ok_or_else(invalid)?.1)
			.ok_or_else(invalid)?;
		(
			inspect::invocation(first.call.symbolic()).owner().clone(),
			first.site.id,
		)
	};
	budget.retain(const { size_of::<Profiles>() + size_of::<[usize; 2]>() })?;
	let limit = budget
		.limit
		.saturating_sub(budget.retained)
		.saturating_sub(budget.live);
	let (_, sizing) = caller::sizing(owner.program(), usize::MAX).map_err(|_| storage())?;
	budget.admit(sizing)?;
	let calls = order
		.iter()
		.filter_map(|&(_, index)| roots.get(index).map(|root| &root.call));
	let layout = finite::Layout::publication(&owner, calls, limit).ok_or_else(storage)?;
	budget.expression = Some(layout.caller().expression());
	budget.retain(layout.caller().index_bytes().ok_or_else(storage)?)?;
	let index = caller::Index::new(&owner, layout.caller())?;
	let mut walk = Walk::new(&owner, budget);
	for &(_, index) in order {
		let site = roots.get_mut(index).ok_or_else(invalid)?;
		let call = site.call.symbolic();
		if call.repeat().get() != 0 {
			let n = call.controls().len();
			walk.budget.admit(n)?;
			let mut signs = Vec::new();
			signs.try_reserve_exact(n).map_err(allocation)?;
			signs.extend(
				call.controls()
					.iter()
					.map(|c| c.state() == ControlState::One),
			);
			site.profile =
				Some(walk.include(call.identity().1, signs, 1, Some(call.repeat().get()))?);
		}
	}
	walk.drain(observe)?;
	drop(walk.pending);
	walk.budget.pending = 0;
	let dispatch = FiniteDispatch {
		id,
		profiles: Arc::new(walk.profiles),
	};
	Ok((Group { dispatch, index }, layout, walk.budget))
}
