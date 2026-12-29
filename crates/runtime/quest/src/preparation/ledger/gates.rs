//! Exact gate decompositions shared by direct requests and oracle bodies.

use super::{Budget, Kind};
use crate::{Error, Result};
use quest_compile::{
	GateAction,
	dispatch_recipe::{GateDecomposition, GateRecipeKey, GateRecipeLibrary},
};
use std::collections::BTreeMap;

/// The index is only needed during the walk. The prepared operands keep
/// their own references to the immutable decompositions.
#[derive(Default)]
pub(in crate::preparation) struct GateRequests<'library> {
	pub(super) library: Option<&'library mut GateRecipeLibrary>,
	index: BTreeMap<GateRecipeKey, GateDecomposition>,
	pub(super) occurrences: usize,
}

impl GateRequests<'_> {
	pub(super) fn shared_decompositions(&self, private: usize) -> Result<usize> {
		self.index.len().checked_sub(private).ok_or(Error::Overflow)
	}

	pub(in crate::preparation) fn request(
		&mut self,
		action: &GateAction,
		budget: &mut Budget,
	) -> Result<GateDecomposition> {
		let occurrences = self.occurrences.checked_add(1).ok_or(Error::Overflow)?;
		let handle = self.decomposition(action, budget)?;
		self.occurrences = occurrences;
		Ok(handle)
	}
	/// The second direction of a retained gate does not add an occurrence.
	pub(in crate::preparation) fn pair(
		&mut self,
		action: &GateAction,
		budget: &mut Budget,
	) -> Result<[GateDecomposition; 2]> {
		Ok([
			self.request(action, budget)?,
			self.decomposition(&action.adjoint(), budget)?,
		])
	}

	fn decomposition(
		&mut self,
		action: &GateAction,
		budget: &mut Budget,
	) -> Result<GateDecomposition> {
		let key = GateRecipeKey::new(action)?;
		if let Some(handle) = self.index.get(&key) {
			return Ok(handle.clone());
		}
		// Model a full root node up front. Allow four key/handle slots
		// per additional key for partially filled nodes, links and splits.
		let lookup = if self.index.is_empty() {
			1024
		} else {
			const { 4 * size_of::<(GateRecipeKey, GateDecomposition)>() }
		};
		budget.total_with(lookup)?;
		let shared = match &mut self.library {
			Some(library) => library.get_or_insert(key)?,
			None => None,
		};
		let handle = if let Some(handle) = shared {
			handle
		} else {
			budget.total_with(
				GateDecomposition::ALLOCATION_BYTES
					.checked_add(lookup)
					.ok_or(Error::Overflow)?,
			)?;
			budget.charge(
				Kind::GateDecomposition,
				1,
				GateDecomposition::ALLOCATION_BYTES,
			)?;
			key.decompose()?
		};
		budget.charge(Kind::GateLookup, 1, lookup)?;
		self.index.insert(key, handle.clone());
		Ok(handle)
	}
}
