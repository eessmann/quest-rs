//! The oracle-bodies kind: shared canonical bodies, every control profile they are
//! reached under, and the reusable frames that dispatch them.
mod admit;
mod dispatch;

pub use dispatch::OracleCache;

use super::ledger::{Budget, Kind, OracleId};
use crate::{Error, Result};
use quest_compile::{
	OracleFragment,
	dispatch_recipe::{
		OracleProfile, RecipeLimits, discover_oracle_profiles_with_limits,
		oracle_profile_storage_bytes,
	},
};
use std::collections::BTreeMap;

/// Each body costs a fixed allowance; each profile, its controls plus an allowance.
const BODY_BYTES: usize = 256;
const PROFILE_BYTES: usize = 128;

/// Discovered bodies and, per body, every control profile at its deepest call depth.
#[derive(Default)]
pub struct OracleBodies {
	bodies: Vec<OracleFragment>,
	profiles: Vec<BTreeMap<Vec<bool>, usize>>,
	depth: usize,
}
impl OracleBodies {
	pub(super) fn index(&self, fragment: &OracleFragment) -> Option<OracleId> {
		self.bodies
			.iter()
			.position(|body| body.shares_storage_with(fragment))
			.map(OracleId::new)
	}
	/// Discover the body and its nested calls under this profile. The temporary
	/// discovery and the retained bodies and profiles share one budget.
	pub(super) fn include(
		&mut self,
		fragment: &OracleFragment,
		controls: &[bool],
		depth: usize,
		max_qubits: usize,
		budget: &mut Budget,
	) -> Result<OracleId> {
		if depth > 64
			|| controls
				.len()
				.checked_add(fragment.num_qubits())
				.ok_or(Error::Overflow)?
				> max_qubits
		{
			return Err(Error::Value(
				"oracle interface exceeds register or nesting bounds",
			));
		}
		if let Some(index) = self.index(fragment)
			&& self
				.profiles
				.get(index.index())
				.and_then(|profiles| profiles.get(controls))
				.is_some_and(|previous| *previous >= depth)
		{
			return Ok(index);
		}
		let discovered = discover_oracle_profiles_with_limits(
			fragment,
			controls,
			depth,
			max_qubits,
			RecipeLimits::default().with_storage_cap(budget.remaining()?),
		)?;
		let new_body_count = self.admit_discovery(&discovered, max_qubits, budget)?;
		// Discovery stays live while bodies and profiles are copied. Its admission
		// covers their overlap, and the discovery drops after the loop.
		self.bodies
			.try_reserve(new_body_count)
			.map_err(|_| Error::Allocation)?;
		self.profiles
			.try_reserve(new_body_count)
			.map_err(|_| Error::Allocation)?;
		for entry in discovered {
			self.depth = self.depth.max(entry.depth());
			let index = if let Some(index) = self.index(entry.fragment()) {
				index.index()
			} else {
				budget.charge(Kind::OracleBodies, 1, BODY_BYTES)?;
				let index = self.bodies.len();
				self.bodies.push(entry.fragment().clone());
				self.profiles.push(BTreeMap::new());
				index
			};
			let profiles = self
				.profiles
				.get_mut(index)
				.ok_or(Error::Value("oracle body index"))?;
			let previous = profiles.get(entry.signed_controls()).copied();
			if previous.is_some_and(|previous| previous >= entry.depth()) {
				continue;
			}
			if previous.is_none() {
				budget.charge(
					Kind::OracleBodies,
					0,
					profile_bytes(entry.signed_controls())?,
				)?;
			}
			profiles.insert(entry.signed_controls().to_vec(), entry.depth());
		}
		self.index(fragment)
			.ok_or(Error::Value("missing oracle body"))
	}
	/// Work and storage for publishing a discovery, admitted before anything is copied.
	fn admit_discovery(
		&self,
		discovered: &[OracleProfile],
		max_qubits: usize,
		budget: &Budget,
	) -> Result<usize> {
		let temporary_bytes = oracle_profile_storage_bytes(discovered)?;
		let comparison_work = discovered
			.len()
			.checked_mul(
				self.bodies
					.len()
					.checked_add(discovered.len())
					.ok_or(Error::Overflow)?,
			)
			.and_then(|n| n.checked_mul(max_qubits.checked_add(1)?))
			.ok_or(Error::Overflow)?;
		let work_limit = RecipeLimits::default().work();
		if comparison_work > work_limit {
			return Err(Error::Budget {
				requested: comparison_work,
				available: work_limit,
			});
		}
		let mut persistent_delta = 0usize;
		let mut new_body_count = 0usize;
		for (position, entry) in discovered.iter().enumerate() {
			let existing = self.index(entry.fragment());
			if existing.is_none()
				&& !discovered
					.get(..position)
					.ok_or(Error::Overflow)?
					.iter()
					.any(|prior| prior.fragment().shares_storage_with(entry.fragment()))
			{
				new_body_count = new_body_count.checked_add(1).ok_or(Error::Overflow)?;
				persistent_delta = persistent_delta
					.checked_add(BODY_BYTES)
					.ok_or(Error::Overflow)?;
			}
			if existing
				.and_then(|index| self.profiles.get(index.index()))
				.is_none_or(|profiles| !profiles.contains_key(entry.signed_controls()))
			{
				persistent_delta = persistent_delta
					.checked_add(profile_bytes(entry.signed_controls())?)
					.ok_or(Error::Overflow)?;
			}
		}
		budget.total_with(
			temporary_bytes
				.checked_add(persistent_delta)
				.ok_or(Error::Overflow)?,
		)?;
		Ok(new_body_count)
	}
	/// Discover every oracle body a structured program can reach, with the control
	/// profile each call path gives it.
	pub(super) fn structured(
		&mut self,
		num_qubits: usize,
		ssa: &quest_compile::language::ssa::VerifiedProgram,
		oracles: &BTreeMap<usize, OracleFragment>,
		budget: &mut Budget,
	) -> Result<()> {
		if !ssa.requirements().oracle() {
			return Ok(());
		}
		let mut visited = BTreeMap::new();
		self.structured_region(
			num_qubits,
			ssa,
			oracles,
			ssa.program().entry,
			&[],
			1,
			&mut visited,
			budget,
		)
	}
	#[expect(
		clippy::too_many_arguments,
		reason = "Avoids requiring a full Program<Executable> when preparing TargetProgram"
	)]
	fn structured_region(
		&mut self,
		num_qubits: usize,
		ssa: &quest_compile::language::ssa::VerifiedProgram,
		oracles: &BTreeMap<usize, OracleFragment>,
		region: quest_compile::language::ssa::RegionId,
		inherited: &[bool],
		depth: usize,
		visited: &mut BTreeMap<(usize, Vec<bool>), usize>,
		budget: &mut Budget,
	) -> Result<()> {
		use quest_compile::language::ssa::{GateModifier, InstructionKind};
		if depth > 64 || inherited.len() > num_qubits {
			return Err(Error::Value(
				"structured oracle control or call-depth bound",
			));
		}
		let key = (region.index(), inherited.to_vec());
		if visited.get(&key).is_some_and(|previous| *previous >= depth) {
			return Ok(());
		}
		if !visited.contains_key(&key) {
			budget.charge(Kind::OracleBodies, 0, profile_bytes(inherited)?)?;
		}
		visited.insert(key, depth);
		let body = ssa
			.program()
			.regions
			.get(region.index())
			.ok_or(Error::Value("structured oracle region"))?;
		if let Some(oracle) = &body.oracle {
			let fragment = oracles
				.get(&oracle.index())
				.ok_or(Error::Value("missing structured oracle capture"))?;
			self.include(fragment, inherited, 1, num_qubits, budget)?;
			return Ok(());
		}
		for block in ssa.blocks().iter().filter(|block| block.region == region) {
			for instruction in &block.instructions {
				if let InstructionKind::Call {
					region, modifiers, ..
				} = &instruction.kind
				{
					let mut controls = inherited.to_vec();
					for modifier in modifiers {
						if let GateModifier::Control { positive, count } = modifier {
							let total =
								controls.len().checked_add(*count).ok_or(Error::Overflow)?;
							if total > num_qubits {
								return Err(Error::Value(
									"structured oracle controls exceed register",
								));
							}
							controls.extend(std::iter::repeat_n(*positive, *count));
						}
					}
					self.structured_region(
						num_qubits,
						ssa,
						oracles,
						*region,
						&controls,
						depth.checked_add(1).ok_or(Error::Overflow)?,
						visited,
						budget,
					)?;
				}
			}
		}
		Ok(())
	}
	/// Transient scratch for counting the dispatch schedule of every retained profile.
	#[cfg(feature = "qsvt")]
	pub(super) fn dispatch_scratch_bytes(&self) -> Result<usize> {
		self.profiles.iter().try_fold(0_usize, |bytes, profiles| {
			profiles
				.len()
				.checked_mul(256)
				.and_then(|n| bytes.checked_add(n))
				.ok_or(Error::Overflow)
		})
	}
}
fn profile_bytes(controls: &[bool]) -> Result<usize> {
	controls
		.len()
		.checked_add(PROFILE_BYTES)
		.ok_or(Error::Overflow)
}

#[cfg(test)]
mod tests {
	use super::*;
	use googletest::prelude::*;
	use quest_compile::{Gate, QuantumRegionBuilder};

	fn body() -> crate::Result<OracleFragment> {
		let mut builder = QuantumRegionBuilder::new(1, 0)?;
		builder.gate(Gate::X, &[builder.qubit(0)?], &[])?;
		Ok(OracleFragment::builder(builder.finish()?.bind(&[])?)
			.matrix_tolerance(1e-12)?
			.build()?)
	}
	fn budget(available: usize) -> Budget {
		Budget::new(available)
	}
	#[gtest]
	fn cached_oracle_profile_still_validates_depth_and_width() -> googletest::Result<()> {
		let fragment = body()?;
		let mut bodies = OracleBodies::default();
		let mut budget = budget(4096);
		bodies.include(&fragment, &[], 1, 1, &mut budget)?;
		expect_true!(bodies.include(&fragment, &[], 65, 1, &mut budget).is_err());
		expect_true!(bodies.include(&fragment, &[], 1, 0, &mut budget).is_err());
		Ok(())
	}
	#[gtest]
	fn bodies_keep_distinct_profiles_and_the_deepest_shared_path() -> googletest::Result<()> {
		let leaf = body()?;
		let mut builder = QuantumRegionBuilder::new(1, 0)?;
		builder.oracle(&leaf, &[builder.qubit(0)?], &[])?;
		let outer = OracleFragment::builder(builder.finish()?.bind(&[])?)
			.matrix_tolerance(1e-12)?
			.build()?;
		let mut bodies = OracleBodies::default();
		let mut budget = budget(usize::MAX);
		bodies.include(&leaf, &[false], 1, 2, &mut budget)?;
		bodies.include(&leaf.adjoint(), &[true], 1, 2, &mut budget)?;
		bodies.include(&outer, &[false], 1, 2, &mut budget)?;
		expect_eq!(bodies.bodies.len(), 2);
		expect_eq!(bodies.depth, 2);
		let profiles = bodies
			.profiles
			.first()
			.ok_or(Error::Value("missing profile"))?;
		expect_eq!(profiles.len(), 2);
		expect_eq!(profiles.get(&vec![false]), Some(&2));
		Ok(())
	}
}
