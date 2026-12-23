//! Signed matrix descriptors and their physical pairs in first-request order.

use super::{Budget, Kind, PreparationInputs};
use crate::{
	Error, Result,
	execution::{self, MatrixDispatch, MatrixUpload, NativeMatrix},
	values::{bytes_for, matrix_buffer},
};
use quest_compile::{
	NumericalOperator,
	dispatch_recipe::{MatrixKey, MatrixRecipe},
};
use std::collections::BTreeMap;

/// One signed descriptor, independent of the physical pair it selects.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct MatrixId(usize);
impl MatrixId {
	const fn index(self) -> usize {
		self.0
	}
}

#[derive(Clone, Copy)]
struct MatrixPairId(usize);

type PairRequest = (NumericalOperator, Vec<bool>);

/// A signed descriptor selects a pair by first occurrence. Embedded pairs
/// already contain their signs, so only native controls need dispatch states.
pub(super) struct MatrixProfile {
	pair: MatrixPairId,
	pub(super) states: Vec<i32>,
}

/// The retained operators keep the addresses in both lookup tables live.
/// Only the insertion-ordered vectors reach materialization.
#[derive(Default)]
pub(super) struct MatrixVariants {
	profiles: Vec<MatrixProfile>,
	pairs: Vec<PairRequest>,
	ids: BTreeMap<MatrixKey, MatrixId>,
	pair_ids: BTreeMap<MatrixKey, MatrixPairId>,
}
impl MatrixVariants {
	/// Unitary evidence and recipe sizing are checked even for a repeat: an invalid
	/// request never shortcuts admission.
	pub(super) fn request(
		&mut self,
		matrix: &NumericalOperator,
		profile: &[bool],
		width: usize,
		inputs: &PreparationInputs,
		budget: &mut Budget,
	) -> Result<MatrixId> {
		execution::admit_native_unitary(matrix, inputs.fingerprint.validation_epsilon)?;
		let recipe = MatrixRecipe::new(matrix, profile)?;
		if usize::try_from(recipe.width()).map_err(|_| Error::Overflow)? > width {
			return Err(Error::Value("matrix and controls exceed register width"));
		}
		let entries = matrix_entries(recipe)?;
		let key = recipe.profile_key();
		if let Some(&id) = self.ids.get(&key) {
			return Ok(id);
		}
		let pair_key = recipe.pair_key();
		let existing = self.pair_ids.get(&pair_key).copied();
		let mut charge = MatrixCharge::profile(recipe, self.ids.is_empty())?;
		if existing.is_none() {
			charge.add_pair(matrix, recipe, entries, inputs.gpu)?;
		}
		// Each exact growth can briefly keep its old buffer. The two growths
		// happen in sequence, so only the larger overlap needs headroom.
		let overlap = std::mem::size_of_val(self.profiles.as_slice()).max(if existing.is_none() {
			std::mem::size_of_val(self.pairs.as_slice())
		} else {
			0
		});
		charge.check(budget, overlap)?;

		let mut states = Vec::new();
		let mut embedding = Vec::new();
		if recipe.uses_native_controls() {
			states = matrix_buffer(profile.len())?;
			states.extend(profile.iter().copied().map(i32::from));
		} else if existing.is_none() {
			embedding = matrix_buffer(profile.len())?;
			embedding.extend_from_slice(profile);
		}
		reserve_slot(&mut self.profiles)?;
		if existing.is_none() {
			reserve_slot(&mut self.pairs)?;
		}
		budget.charge(Kind::MatrixVariant, 1, charge.retained)?;
		budget.charge(Kind::MatrixLookup, 0, charge.lookup)?;
		budget.charge(Kind::MatrixUpload, 0, charge.upload)?;
		let pair = existing.unwrap_or_else(|| {
			let id = MatrixPairId(self.pairs.len());
			self.pairs.push((matrix.clone(), embedding));
			self.pair_ids.insert(pair_key, id);
			id
		});
		let id = MatrixId(self.profiles.len());
		self.profiles.push(MatrixProfile { pair, states });
		self.ids.insert(key, id);
		Ok(id)
	}

	/// Stage the uploads and reserve every slot before native materialization.
	pub(super) fn admit(self) -> Result<(MatrixPool, Vec<MatrixUpload>)> {
		let mut pairs = matrix_buffer(self.pairs.len())?;
		for (matrix, embedding) in &self.pairs {
			pairs.push(MatrixUpload::new(MatrixRecipe::new(matrix, embedding)?)?);
		}
		let pool = MatrixPool {
			profiles: self.profiles,
			pairs: matrix_buffer(self.pairs.len())?,
		};
		Ok((pool, pairs))
	}
}

// Each vector slot is charged once. Reject any spare capacity outside
// that admission before publishing a new descriptor or pair.
fn reserve_slot<T>(slots: &mut Vec<T>) -> Result<()> {
	let target = slots.len().checked_add(1).ok_or(Error::Overflow)?;
	slots.try_reserve_exact(1).map_err(|_| Error::Allocation)?;
	if slots.capacity() != target {
		return Err(Error::Allocation);
	}
	Ok(())
}

fn matrix_entries(recipe: MatrixRecipe<'_>) -> Result<usize> {
	crate::native_admission::matrix_elements(
		if recipe.is_diagonal() {
			crate::native_admission::MatrixKind::DiagMatr
		} else {
			crate::native_admission::MatrixKind::CompMatr
		},
		usize::try_from(recipe.native_dimension().ilog2()).map_err(|_| Error::Overflow)?,
	)
}

/// Distinguish the three release points before the first allocation.
struct MatrixCharge {
	retained: usize,
	lookup: usize,
	upload: usize,
}
impl MatrixCharge {
	const KEY: usize = size_of::<MatrixKey>() + 256;

	fn profile(recipe: MatrixRecipe<'_>, first: bool) -> Result<Self> {
		let states = if recipe.uses_native_controls() {
			recipe
				.signed_profile()
				.len()
				.checked_mul(size_of::<i32>())
				.ok_or(Error::Overflow)?
		} else {
			0
		};
		Ok(Self {
			retained: size_of::<MatrixProfile>()
				.checked_add(states)
				.ok_or(Error::Overflow)?,
			// Allow both root nodes on the first key, then links and splits per key.
			lookup: Self::KEY
				.checked_add(if first { 2048 } else { 0 })
				.ok_or(Error::Overflow)?,
			upload: 0,
		})
	}
	fn add_pair(
		&mut self,
		matrix: &NumericalOperator,
		recipe: MatrixRecipe<'_>,
		entries: usize,
		gpu: bool,
	) -> Result<()> {
		let embedding = if recipe.uses_native_controls() {
			0
		} else {
			recipe.signed_profile().len()
		};
		// Of the conservative 12 CPU / 16 GPU copies in native admission,
		// two are the Rust forward and adjoint buffers. The remainder
		// models the pair including native overhead and any GPU mirrors.
		let native = bytes_for(entries, if gpu { 14 } else { 10 })?;
		self.retained = self
			.retained
			.checked_add(native)
			.and_then(|n| n.checked_add(matrix.bytes()))
			.and_then(|n| n.checked_add(size_of::<NativeMatrix>()))
			.ok_or(Error::Overflow)?;
		self.lookup = self
			.lookup
			.checked_add(const { Self::KEY + size_of::<PairRequest>() })
			.and_then(|n| n.checked_add(embedding))
			.ok_or(Error::Overflow)?;
		self.upload = bytes_for(entries, 2)?
			.checked_add(size_of::<MatrixUpload>())
			.ok_or(Error::Overflow)?;
		Ok(())
	}
	fn check(&self, budget: &Budget, overlap: usize) -> Result<()> {
		let extra = self
			.retained
			.checked_add(self.lookup)
			.and_then(|n| n.checked_add(self.upload))
			.and_then(|n| n.checked_add(overlap))
			.ok_or(Error::Overflow)?;
		budget.total_with(extra)?;
		Ok(())
	}
}

pub(in crate::preparation) struct MatrixPool {
	pub(super) profiles: Vec<MatrixProfile>,
	pub(super) pairs: Vec<NativeMatrix>,
}
impl MatrixPool {
	#[cfg(any(feature = "qsvt", all(feature = "mpi", quest_native_mpi)))]
	pub(super) fn pair_ids(&self) -> impl ExactSizeIterator<Item = usize> {
		self.profiles.iter().map(|profile| profile.pair.0)
	}

	pub(in crate::preparation) fn get(&self, id: MatrixId) -> Result<MatrixDispatch<'_>> {
		let profile = self
			.profiles
			.get(id.index())
			.ok_or(Error::Value("unmaterialized matrix profile"))?;
		Ok(MatrixDispatch {
			pair: self
				.pairs
				.get(profile.pair.0)
				.ok_or(Error::Value("unmaterialized matrix pair"))?,
			states: &profile.states,
		})
	}
}
