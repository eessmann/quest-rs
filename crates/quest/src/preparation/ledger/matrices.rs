//! Signed matrix descriptors and their physical pairs in first-request order.

use super::{Budget, Kind, PreparationInputs};
use crate::{
	Error, Result,
	execution::{self, MatrixDispatch, MatrixUpload, NativeMatrix},
	values::{bytes_for, reserve_vec},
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

/// A signed descriptor selects a pair by first occurrence. Embedded pairs
/// already contain their signs, so only native controls need dispatch states.
pub(super) struct MatrixProfile {
	pub(super) pair: usize,
	pub(super) states: Vec<i32>,
}

/// The retained operators keep the addresses in both lookup tables live.
/// Only the insertion-ordered vectors reach materialization.
#[derive(Default)]
pub(super) struct MatrixVariants {
	profiles: Vec<MatrixProfile>,
	pairs: Vec<(NumericalOperator, Vec<bool>)>,
	ids: BTreeMap<MatrixKey, MatrixId>,
	pair_ids: BTreeMap<MatrixKey, usize>,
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
		let pair_bytes = matrix_bytes(matrix, recipe, inputs.gpu)?;
		let key = recipe.profile_key();
		if let Some(&id) = self.ids.get(&key) {
			return Ok(id);
		}
		let pair_key = recipe.pair_key();
		let existing = self.pair_ids.get(&pair_key).copied();
		// Two lookup trees, including their first nodes, and the simultaneous
		// request and dispatch storage. Check the whole delta before allocation.
		let states_len = if recipe.uses_native_controls() {
			profile.len()
		} else {
			0
		};
		let bytes = states_len
			.checked_mul(size_of::<i32>())
			.and_then(|n| {
				n.checked_add(const { size_of::<MatrixProfile>() + size_of::<MatrixKey>() + 256 })
			})
			.and_then(|n| n.checked_add(if self.ids.is_empty() { 2048 } else { 0 }))
			.and_then(|n| n.checked_add(if existing.is_none() { pair_bytes } else { 0 }))
			.ok_or(Error::Overflow)?;
		budget.total_with(bytes)?;
		let mut states = reserve_vec(states_len)?;
		if recipe.uses_native_controls() {
			states.extend(profile.iter().copied().map(i32::from));
		}
		self.profiles
			.try_reserve_exact(1)
			.map_err(|_| Error::Allocation)?;
		let mut embedding = Vec::new();
		if existing.is_none() {
			self.pairs
				.try_reserve_exact(1)
				.map_err(|_| Error::Allocation)?;
			if !recipe.uses_native_controls() {
				embedding = reserve_vec(profile.len())?;
				embedding.extend_from_slice(profile);
			}
		}
		budget.charge(Kind::MatrixVariant, 1, bytes)?;
		let pair = existing.unwrap_or_else(|| {
			let index = self.pairs.len();
			self.pairs.push((matrix.clone(), embedding));
			self.pair_ids.insert(pair_key, index);
			index
		});
		let id = MatrixId(self.profiles.len());
		self.profiles.push(MatrixProfile { pair, states });
		self.ids.insert(key, id);
		Ok(id)
	}

	/// Stage the uploads and reserve every slot before native materialization.
	pub(super) fn admit(self) -> Result<(MatrixPool, Vec<MatrixUpload>)> {
		let mut pairs = reserve_vec(self.pairs.len())?;
		for (matrix, embedding) in &self.pairs {
			pairs.push(MatrixUpload::new(MatrixRecipe::new(matrix, embedding)?)?);
		}
		let pool = MatrixPool {
			profiles: self.profiles,
			pairs: reserve_vec(self.pairs.len())?,
		};
		Ok((pool, pairs))
	}
}

/// Native forward and adjoint storage, staging and key allowance for one pair.
fn matrix_bytes(matrix: &NumericalOperator, recipe: MatrixRecipe<'_>, gpu: bool) -> Result<usize> {
	let entries = crate::native_admission::matrix_elements(
		if recipe.is_diagonal() {
			crate::native_admission::MatrixKind::DiagMatr
		} else {
			crate::native_admission::MatrixKind::CompMatr
		},
		usize::try_from(recipe.native_dimension().ilog2()).map_err(|_| Error::Overflow)?,
	)?;
	let embedding = if recipe.uses_native_controls() {
		0
	} else {
		recipe.signed_profile().len()
	};
	bytes_for(entries, if gpu { 16 } else { 12 })?
		.checked_add(matrix.bytes())
		.and_then(|n| n.checked_add(embedding))
		.and_then(|n| {
			n.checked_add(
				const {
					size_of::<MatrixKey>()
						+ size_of::<(NumericalOperator, Vec<bool>)>()
						+ size_of::<NativeMatrix>()
						+ size_of::<MatrixUpload>()
						+ 256
				},
			)
		})
		.ok_or(Error::Overflow)
}

pub(in crate::preparation) struct MatrixPool {
	pub(super) profiles: Vec<MatrixProfile>,
	pub(super) pairs: Vec<NativeMatrix>,
}
impl MatrixPool {
	pub(in crate::preparation) fn get(&self, id: MatrixId) -> Result<MatrixDispatch<'_>> {
		let profile = self
			.profiles
			.get(id.index())
			.ok_or(Error::Value("unmaterialized matrix profile"))?;
		Ok(MatrixDispatch {
			pair: self
				.pairs
				.get(profile.pair)
				.ok_or(Error::Value("unmaterialized matrix pair"))?,
			states: &profile.states,
		})
	}
}
