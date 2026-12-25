use super::RecipeLimits;
use crate::{ControlState, Error, Operation, OracleFragment, Result};

/// A body and full inherited signed profile requiring native preparation.
#[derive(Debug, Clone)]
pub struct OracleProfile {
	fragment: OracleFragment,
	signed_controls: Vec<bool>,
	depth: usize,
}

/// Conservative live bytes of the temporary discovery result, including Vec growth.
/// # Errors
/// Rejects byte-count overflow.
pub fn oracle_profile_storage_bytes(profiles: &[OracleProfile]) -> Result<usize> {
	profiles.iter().try_fold(0usize, |total, profile| {
		total
			.checked_add(256)
			.and_then(|n| n.checked_add(profile.signed_controls.len()))
			.ok_or(Error::Budget("oracle profile storage"))
	})
}
impl OracleProfile {
	#[must_use]
	pub const fn fragment(&self) -> &OracleFragment {
		&self.fragment
	}
	#[must_use]
	pub fn signed_controls(&self) -> &[bool] {
		&self.signed_controls
	}
	#[must_use]
	pub const fn depth(&self) -> usize {
		self.depth
	}
}

/// Discover unique body/profile pairs across nested calls. The facade consumes
/// this same discovery for its native oracle cache.
/// # Errors
/// Rejects invalid width, excessive depth and profile arithmetic overflow.
pub fn discover_oracle_profiles(
	fragment: &OracleFragment,
	controls: &[bool],
	depth: usize,
	max_qubits: usize,
) -> Result<Vec<OracleProfile>> {
	discover_oracle_profiles_with_limits(
		fragment,
		controls,
		depth,
		max_qubits,
		RecipeLimits::default(),
	)
}

/// Discover under caller-reserved work, profile and retained storage ceilings.
/// # Errors
/// Rejects exhausted allowance before expanding another body/profile pair.
#[expect(
	clippy::too_many_lines,
	reason = "Bounded recursive discovery keeps profile admission and traversal together"
)]
pub fn discover_oracle_profiles_with_limits(
	fragment: &OracleFragment,
	controls: &[bool],
	depth: usize,
	max_qubits: usize,
	limits: RecipeLimits,
) -> Result<Vec<OracleProfile>> {
	struct DiscoveryState {
		result: Vec<OracleProfile>,
		work: usize,
		storage_bytes: usize,
	}
	impl DiscoveryState {
		fn include(
			&mut self,
			fragment: &OracleFragment,
			controls: &[bool],
			depth: usize,
			max_qubits: usize,
			limits: RecipeLimits,
			scratch_live: usize,
		) -> Result<()> {
			self.work = self
				.work
				.checked_add(1)
				.ok_or(Error::Budget("oracle profile work"))?;
			if self.work > limits.work {
				return Err(Error::Budget("oracle profile work"));
			}
			if depth > 64
				|| controls
					.len()
					.checked_add(fragment.num_qubits())
					.ok_or(Error::Budget("oracle interface"))?
					> max_qubits
			{
				return Err(Error::Budget("oracle interface"));
			}
			let comparisons = self
				.result
				.len()
				.checked_mul(
					controls
						.len()
						.checked_add(1)
						.ok_or(Error::Budget("oracle profile work"))?,
				)
				.ok_or(Error::Budget("oracle profile work"))?;
			self.work = self
				.work
				.checked_add(comparisons)
				.ok_or(Error::Budget("oracle profile work"))?;
			if self.work > limits.work {
				return Err(Error::Budget("oracle profile work"));
			}
			if let Some(previous) = self
				.result
				.iter_mut()
				.find(|p| p.fragment.shares_storage_with(fragment) && p.signed_controls == controls)
			{
				if previous.depth >= depth {
					return Ok(());
				}
				previous.depth = depth;
			} else {
				if self.result.len() >= limits.profiles {
					return Err(Error::Budget("oracle profile count"));
				}
				let retained = 256usize
					.checked_add(controls.len())
					.ok_or(Error::Budget("oracle profile storage"))?;
				self.storage_bytes = self
					.storage_bytes
					.checked_add(retained)
					.ok_or(Error::Budget("oracle profile storage"))?;
				if self
					.storage_bytes
					.checked_add(scratch_live)
					.ok_or(Error::Budget("oracle profile storage"))?
					> limits.storage_bytes
				{
					return Err(Error::Budget("oracle profile storage"));
				}
				self.result
					.try_reserve(1)
					.map_err(|_| Error::Budget("oracle profile allocation"))?;
				self.result.push(OracleProfile {
					fragment: fragment.clone(),
					signed_controls: controls.to_vec(),
					depth,
				});
			}
			for operation in fragment.operations() {
				self.work = self
					.work
					.checked_add(1)
					.ok_or(Error::Budget("oracle profile work"))?;
				if self.work > limits.work {
					return Err(Error::Budget("oracle profile work"));
				}
				if let Operation::Oracle {
					fragment: nested,
					controls: local,
					..
				} = operation
				{
					let len = controls
						.len()
						.checked_add(local.len())
						.ok_or(Error::Budget("oracle profile storage"))?;
					self.work = self
						.work
						.checked_add(len)
						.ok_or(Error::Budget("oracle profile work"))?;
					if self.work > limits.work {
						return Err(Error::Budget("oracle profile work"));
					}
					let next_scratch = scratch_live
						.checked_add(len)
						.ok_or(Error::Budget("oracle profile storage"))?;
					if self
						.storage_bytes
						.checked_add(next_scratch)
						.ok_or(Error::Budget("oracle profile storage"))?
						> limits.storage_bytes
					{
						return Err(Error::Budget("oracle profile storage"));
					}
					let mut profile = Vec::new();
					profile
						.try_reserve_exact(len)
						.map_err(|_| Error::Budget("oracle profile allocation"))?;
					profile.extend(
						controls
							.iter()
							.copied()
							.chain(local.iter().map(|c| c.state() == ControlState::One)),
					);
					let next_scratch = scratch_live
						.checked_add(profile.capacity())
						.ok_or(Error::Budget("oracle profile storage"))?;
					if self
						.storage_bytes
						.checked_add(next_scratch)
						.ok_or(Error::Budget("oracle profile storage"))?
						> limits.storage_bytes
					{
						return Err(Error::Budget("oracle profile storage"));
					}
					self.include(
						nested,
						&profile,
						depth
							.checked_add(1)
							.ok_or(Error::Budget("oracle nesting"))?,
						max_qubits,
						limits,
						next_scratch,
					)?;
				}
			}
			Ok(())
		}
	}
	let mut state = DiscoveryState {
		result: Vec::new(),
		work: 0,
		storage_bytes: 0,
	};
	state.include(fragment, controls, depth, max_qubits, limits, 0)?;
	Ok(state.result)
}
