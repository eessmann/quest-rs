//! Signed matrix descriptors and their physical pairs in first-request order.

use super::{Budget, Kind, PreparationInputs, Requests};
use crate::{
	Error, Result,
	execution::{self, MatrixDispatch, MatrixUpload, NativeMatrix},
	values::{bytes_for, matrix_buffer},
};
use quest_compile::{
	NumericalOperator,
	dispatch_recipe::{MatrixRecipe, MatrixTable},
	language::vm::MatrixRequest,
};

/// One signed descriptor, independent of the physical pair it selects.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct MatrixId(usize);
impl MatrixId {
	const fn index(self) -> usize {
		self.0
	}
}

type ProfileKey = (usize, usize);

/// The runtime assigns each signed use in a publication its native
/// descriptor once. Replay needs only the capture and the current signs.
pub struct ProfileMatrices(Vec<(ProfileKey, MatrixId)>);
#[cfg_attr(
	not(test),
	expect(
		dead_code,
		reason = "consumed by the coordinated prepared runtime switch"
	)
)]
impl ProfileMatrices {
	/// Assign native variants after the owner admits its snapshot and bank.
	pub(crate) fn request<'a>(
		requests: &mut Requests<'_>,
		profiles: impl ExactSizeIterator<Item = (usize, &'a NumericalOperator, &'a [bool])>,
	) -> Result<Self> {
		requests.fixed(
			profiles
				.len()
				.checked_mul(size_of::<(ProfileKey, MatrixId)>())
				.ok_or(Error::Overflow)?,
		)?;
		let mut bindings = matrix_buffer(profiles.len())?;
		for (capture, matrix, signs) in profiles {
			let id = requests.matrices.request(
				Source::Capture(matrix),
				signs,
				requests.width,
				&requests.inputs,
				&mut requests.budget,
			)?;
			let key = Self::matrix_key(capture, signs.iter().copied())?;
			bindings.push((key, id));
		}
		bindings.sort_unstable_by_key(|(key, _)| *key);
		Ok(Self(bindings))
	}

	pub(crate) fn get(&self, request: &MatrixRequest<'_>) -> Result<MatrixId> {
		let key = Self::matrix_key(
			request.capture,
			request.controls.iter().map(|control| control.positive),
		)?;
		self.0
			.binary_search_by_key(&key, |(k, _)| *k)
			.ok()
			.and_then(|i| self.0.get(i))
			.map(|&(_, id)| id)
			.ok_or(Error::Value("missing matrix profile"))
	}

	/// A leading one preserves the length, including all-negative prefixes.
	/// Native dimensions already bound each profile below `usize::BITS`.
	fn matrix_key(capture: usize, mut signs: impl Iterator<Item = bool>) -> Result<ProfileKey> {
		let bits = signs.try_fold(1usize, |acc, positive| {
			acc.checked_mul(2)
				.map(|n| n | usize::from(positive))
				.ok_or(Error::Overflow)
		})?;
		Ok((capture, bits))
	}
}

#[derive(Clone, Copy)]
struct MatrixPairId(usize);

/// A verified snapshot already holds and accounts for its entire capture
/// bank. A standalone pair must include the matrix storage in its own charge.
#[derive(Clone, Copy)]
pub(super) enum Source<'a> {
	Standalone(&'a NumericalOperator),
	Capture(&'a NumericalOperator),
	/// A raw finite operand shares the allocation index of bound routines.
	Finite {
		matrix: &'a NumericalOperator,
		retained: usize,
		lookup: usize,
	},
}

type PairRequest = (NumericalOperator, Vec<bool>);

/// A signed descriptor selects a pair by first occurrence. Embedded pairs
/// already contain their signs, so only native controls need dispatch states.
pub(super) struct MatrixProfile {
	pair: MatrixPairId,
	pub(super) states: Vec<i32>,
}

/// The retained operators keep the `Arc` storage handles in both lookup tables live.
/// Only the insertion-ordered vectors reach materialization.
#[derive(Default)]
pub(super) struct MatrixVariants {
	profiles: Vec<MatrixProfile>,
	pairs: Vec<PairRequest>,
	ids: MatrixTable<MatrixId>,
	pair_ids: MatrixTable<MatrixPairId>,
}
impl MatrixVariants {
	/// Unitary evidence and recipe sizing are checked even for a repeat: an invalid
	/// request never shortcuts admission.
	pub(super) fn request(
		&mut self,
		source: Source<'_>,
		profile: &[bool],
		width: usize,
		inputs: &PreparationInputs,
		budget: &mut Budget,
	) -> Result<MatrixId> {
		let (matrix, source_bytes, lookup) = match source {
			Source::Standalone(matrix) => (matrix, matrix.bytes(), 0),
			Source::Capture(matrix) => (matrix, 0, 0),
			Source::Finite {
				matrix,
				retained,
				lookup,
			} => (matrix, retained, lookup),
		};
		execution::admit_native_unitary(matrix, inputs.fingerprint.validation_epsilon)?;
		let recipe = MatrixRecipe::new(matrix, profile)?;
		if usize::try_from(recipe.width()).map_err(|_| Error::Overflow)? > width {
			return Err(Error::Value("matrix and controls exceed register width"));
		}
		let entries = matrix_entries(recipe)?;
		if let Some(&id) = self.ids.get_profile(recipe) {
			// A descriptor can already exist before a raw finite source is indexed.
			if lookup != 0 {
				budget.charge(Kind::NativeLookup, 0, lookup)?;
			}
			return Ok(id);
		}
		let existing = self.pair_ids.get_pair(recipe).copied();
		let mut charge = MatrixCharge::profile(recipe, self.ids.is_empty())?;
		charge.lookup = charge.lookup.checked_add(lookup).ok_or(Error::Overflow)?;
		if existing.is_none() {
			charge.add_pair(source_bytes, recipe, entries, inputs.gpu)?;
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
		budget.charge(Kind::NativeLookup, 0, charge.lookup)?;
		budget.charge(Kind::NativeUpload, 0, charge.upload)?;
		let pair = if let Some(id) = existing {
			id
		} else {
			let id = MatrixPairId(self.pairs.len());
			self.pairs.push((matrix.clone(), embedding));
			self.pair_ids.insert_pair(recipe, id)?;
			id
		};
		let id = MatrixId(self.profiles.len());
		self.profiles.push(MatrixProfile { pair, states });
		self.ids.insert_profile(recipe, id)?;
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
pub(super) fn reserve_slot<T>(slots: &mut Vec<T>) -> Result<()> {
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
	const KEY: usize = MatrixTable::<MatrixId>::entry_bytes() + 128;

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
		source_bytes: usize,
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
			.and_then(|n| n.checked_add(source_bytes))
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
