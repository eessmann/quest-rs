//! The oracle-bodies kind: shared canonical bodies, every control profile they are
//! reached under, and the reusable frames that dispatch them.
use super::ledger::{Budget, GateRequests, Kind, MatrixId, MatrixPool, OracleId};
use crate::{
	Error, Register, RegisterKind, Result,
	execution::{
		NativeControls, control_profile, execute_matrix, execute_recipe, quantum_controls,
	},
	values::reserve_vec,
};
use quest_compile::{
	Executable, GateAction, NumericalOperator, Operation, OracleFragment, Program,
	dispatch_recipe::{
		GateDecomposition, OracleProfile, RecipeLimits, discover_oracle_profiles_with_limits,
		oracle_profile_storage_bytes,
	},
	language::vm::QuantumControl,
};
use std::collections::{BTreeMap, BTreeSet};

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
		plan: &Program<Executable>,
		budget: &mut Budget,
	) -> Result<()> {
		if !plan.ssa().requirements().oracle() {
			return Ok(());
		}
		let mut visited = BTreeMap::new();
		self.structured_region(
			plan,
			plan.ssa().program().entry,
			&[],
			1,
			&mut visited,
			budget,
		)
	}
	fn structured_region(
		&mut self,
		plan: &Program<Executable>,
		region: quest_compile::language::ssa::RegionId,
		inherited: &[bool],
		depth: usize,
		visited: &mut BTreeMap<(usize, Vec<bool>), usize>,
		budget: &mut Budget,
	) -> Result<()> {
		use quest_compile::language::ssa::{GateModifier, InstructionKind};
		if depth > 64 || inherited.len() > plan.num_qubits() {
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
		let body = plan
			.ssa()
			.program()
			.regions
			.get(region.index())
			.ok_or(Error::Value("structured oracle region"))?;
		if let Some(oracle) = &body.oracle {
			let fragment = plan
				.oracle_captures()
				.get(&oracle.index())
				.ok_or(Error::Value("missing structured oracle capture"))?;
			self.include(fragment, inherited, 1, plan.num_qubits(), budget)?;
			return Ok(());
		}
		for block in plan
			.ssa()
			.blocks()
			.iter()
			.filter(|block| block.region == region)
		{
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
							if total > plan.num_qubits() {
								return Err(Error::Value(
									"structured oracle controls exceed register",
								));
							}
							controls.extend(std::iter::repeat_n(*positive, *count));
						}
					}
					self.structured_region(
						plan,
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
	/// Request every body's matrix variants under every profile it is reached by,
	/// charge its ops and frames, and build its Rust dispatch. Nothing native.
	pub(super) fn admit(
		self,
		width: usize,
		budget: &mut Budget,
		gates: &mut GateRequests<'_>,
		mut matrix: impl FnMut(&NumericalOperator, &[bool], &mut Budget) -> Result<MatrixId>,
	) -> Result<OracleCache> {
		if self.bodies.is_empty() {
			return OracleCache::empty();
		}
		budget.charge(
			Kind::OracleBodies,
			0,
			OracleFragment::shared_storage_bytes(&self.bodies)?,
		)?;
		budget.charge(
			Kind::Scratch,
			0,
			width
				.checked_mul(self.depth.saturating_add(2))
				.and_then(|n| n.checked_mul(128))
				.ok_or(Error::Overflow)?,
		)?;
		let mut used = BTreeSet::new();
		let mut bodies = reserve_vec(self.bodies.len())?;
		for (body, profiles) in self.bodies.iter().zip(&self.profiles) {
			budget.charge(
				Kind::OracleBodies,
				0,
				body.operations()
					.len()
					.checked_mul(256.max(size_of::<OracleOp>()))
					.ok_or(Error::Overflow)?,
			)?;
			let mut operations = reserve_vec(body.operations().len())?;
			for operation in body.operations() {
				operations.push(self.admit_operation(
					operation,
					profiles,
					budget,
					gates,
					&mut matrix,
					&mut used,
				)?);
			}
			bodies.push(operations);
		}
		let mut frames = reserve_vec(self.depth)?;
		for _ in 0..self.depth {
			frames.push(Frame {
				targets: reserve_vec(width)?,
				controls: reserve_vec(width)?,
			});
		}
		Ok(OracleCache {
			matrix_count: used.len(),
			bodies,
			frames,
			leaf: Leaf {
				targets: reserve_vec(width)?,
				profile: reserve_vec(width)?,
				controls: NativeControls::with_capacity(width, false)?,
			},
		})
	}
	fn admit_operation(
		&self,
		operation: &Operation,
		profiles: &BTreeMap<Vec<bool>, usize>,
		budget: &mut Budget,
		gates: &mut GateRequests<'_>,
		matrix: &mut impl FnMut(&NumericalOperator, &[bool], &mut Budget) -> Result<MatrixId>,
		used: &mut BTreeSet<MatrixId>,
	) -> Result<OracleOp> {
		let (targets, controls) = match operation {
			Operation::Gate {
				targets, controls, ..
			}
			| Operation::Numerical {
				targets, controls, ..
			}
			| Operation::Oracle {
				targets, controls, ..
			} => (targets.len(), controls.len()),
			Operation::GlobalPhase { controls, .. } => (0, controls.len()),
			_ => (0, 0),
		};
		budget.charge(
			Kind::OracleBodies,
			0,
			targets
				.checked_mul(size_of::<usize>())
				.and_then(|n| n.checked_add(controls.checked_mul(size_of::<QuantumControl>())?))
				.ok_or(Error::Overflow)?,
		)?;
		let local = |targets: &[quest_compile::QubitId]| {
			targets.iter().map(|target| target.index()).collect()
		};
		Ok(match operation {
			Operation::Gate {
				gate,
				targets,
				controls,
			} => OracleOp::gate(
				&GateAction::Gate(gate.clone()),
				local(targets),
				controls,
				gates,
				budget,
			)?,
			Operation::GlobalPhase { radians, controls } => OracleOp::gate(
				&GateAction::GlobalPhase(*radians),
				Vec::new(),
				controls,
				gates,
				budget,
			)?,
			Operation::Oracle {
				fragment,
				targets,
				controls,
			} => OracleOp::Call {
				body: self
					.index(fragment)
					.ok_or(Error::Value("missing oracle body"))?,
				targets: local(targets),
				controls: quantum_controls(controls),
				adjoint: fragment.is_adjoint(),
			},
			Operation::Numerical {
				matrix: numerical,
				targets,
				controls,
			} => {
				let mut variants = BTreeMap::new();
				for profile in profiles.keys() {
					let count = profile
						.len()
						.checked_add(controls.len())
						.ok_or(Error::Overflow)?;
					budget.charge(
						Kind::OracleBodies,
						0,
						count
							.saturating_add(1)
							.checked_mul(128)
							.and_then(|n| n.checked_add(count.checked_mul(128)?))
							.ok_or(Error::Overflow)?,
					)?;
					let signed = profile
						.iter()
						.copied()
						.chain(control_profile(controls))
						.collect::<Vec<_>>();
					let id = matrix(numerical, &signed, budget)?;
					used.insert(id);
					variants.insert(signed, id);
				}
				OracleOp::Numerical {
					variants,
					targets: local(targets),
					controls: quantum_controls(controls),
				}
			}
			Operation::Barrier { .. } => OracleOp::Barrier,
			_ => return Err(Error::Unsupported("effect in coherent oracle")),
		})
	}
}
fn profile_bytes(controls: &[bool]) -> Result<usize> {
	controls
		.len()
		.checked_add(PROFILE_BYTES)
		.ok_or(Error::Overflow)
}

impl OracleOp {
	// Control signs inherited from a caller are available only at replay.
	// They change the native toggle count, never the decomposition itself.
	fn gate(
		action: &GateAction,
		targets: Vec<usize>,
		controls: &[quest_compile::Control],
		gates: &mut GateRequests<'_>,
		budget: &mut Budget,
	) -> Result<Self> {
		Ok(Self::Gate {
			forward: gates.request(action, budget)?,
			adjoint: gates.decomposition(&action.adjoint(), budget)?,
			targets,
			controls: quantum_controls(controls),
		})
	}
}

enum OracleOp {
	Gate {
		forward: GateDecomposition,
		adjoint: GateDecomposition,
		targets: Vec<usize>,
		controls: Vec<QuantumControl>,
	},
	Numerical {
		variants: BTreeMap<Vec<bool>, MatrixId>,
		targets: Vec<usize>,
		controls: Vec<QuantumControl>,
	},
	Call {
		body: OracleId,
		targets: Vec<usize>,
		controls: Vec<QuantumControl>,
		adjoint: bool,
	},
	Barrier,
}
/// The admitted Rust dispatch of every body, with frames reused across runs.
pub struct OracleCache {
	matrix_count: usize,
	bodies: Vec<Vec<OracleOp>>,
	frames: Vec<Frame>,
	leaf: Leaf,
}
struct Frame {
	targets: Vec<usize>,
	controls: Vec<QuantumControl>,
}
struct Leaf {
	targets: Vec<i32>,
	controls: NativeControls,
	profile: Vec<bool>,
}
impl OracleCache {
	fn empty() -> Result<Self> {
		Ok(Self {
			matrix_count: 0,
			bodies: Vec::new(),
			frames: Vec::new(),
			leaf: Leaf {
				targets: Vec::new(),
				profile: Vec::new(),
				controls: NativeControls::with_capacity(0, false)?,
			},
		})
	}
	pub(super) fn run<K: RegisterKind>(
		&mut self,
		body: OracleId,
		targets: &[usize],
		controls: &[QuantumControl],
		adjoint: bool,
		register: &mut Register<'_, K>,
		matrices: &MatrixPool,
	) -> Result<()> {
		for &target in targets {
			register.check_qubit(target)?;
		}
		for control in controls {
			register.check_qubit(control.qubit)?;
		}
		execute_body(
			&self.bodies,
			matrices,
			&mut self.frames,
			&mut self.leaf,
			body,
			targets,
			controls,
			adjoint,
			register,
		)
	}
	pub(super) const fn body_count(&self) -> usize {
		self.bodies.len()
	}
	pub(super) const fn matrix_count(&self) -> usize {
		self.matrix_count
	}
}
fn bounded_push<T>(output: &mut Vec<T>, value: T) -> Result<()> {
	if output.len() == output.capacity() {
		return Err(Error::Value("oracle remapping scratch exhausted"));
	}
	output.push(value);
	Ok(())
}
impl Frame {
	fn remap(
		&mut self,
		local: &[usize],
		controls: &[QuantumControl],
		mapping: &[usize],
		inherited: &[QuantumControl],
	) -> Result<()> {
		self.targets.clear();
		self.controls.clear();
		for &target in local {
			bounded_push(
				&mut self.targets,
				*mapping
					.get(target)
					.ok_or(Error::Value("oracle local target"))?,
			)?;
		}
		for &control in inherited {
			bounded_push(&mut self.controls, control)?;
		}
		for control in controls {
			bounded_push(
				&mut self.controls,
				QuantumControl {
					qubit: *mapping
						.get(control.qubit)
						.ok_or(Error::Value("oracle local control"))?,
					positive: control.positive,
				},
			)?;
		}
		Ok(())
	}
}
impl Leaf {
	fn remap(&mut self, frame: &Frame) -> Result<()> {
		self.targets.clear();
		self.profile.clear();
		for target in &frame.targets {
			bounded_push(
				&mut self.targets,
				i32::try_from(*target).map_err(|_| Error::Overflow)?,
			)?;
		}
		for control in &frame.controls {
			bounded_push(&mut self.profile, control.positive)?;
		}
		self.controls.load(
			frame.controls.iter().map(|control| {
				Ok((
					i32::try_from(control.qubit).map_err(|_| Error::Overflow)?,
					control.positive,
				))
			}),
			self.targets.first().copied(),
		)?;
		Ok(())
	}
}
#[expect(
	clippy::too_many_arguments,
	reason = "Recursion borrows disjoint immutable cache and bounded mutable scratch with the live register"
)]
fn execute_body<K: RegisterKind>(
	bodies: &[Vec<OracleOp>],
	matrices: &MatrixPool,
	frames: &mut [Frame],
	leaf: &mut Leaf,
	body: OracleId,
	mapping: &[usize],
	inherited: &[QuantumControl],
	adjoint: bool,
	register: &mut Register<'_, K>,
) -> Result<()> {
	let operations = bodies
		.get(body.index())
		.ok_or(Error::Value("oracle body index"))?;
	let (frame, rest) = frames
		.split_first_mut()
		.ok_or(Error::Value("oracle nesting scratch"))?;
	for position in 0..operations.len() {
		let index = if adjoint {
			operations
				.len()
				.checked_sub(position.saturating_add(1))
				.ok_or(Error::Overflow)?
		} else {
			position
		};
		let operation = operations
			.get(index)
			.ok_or(Error::Value("oracle operation index"))?;
		let (targets, controls) = match operation {
			OracleOp::Gate {
				targets, controls, ..
			}
			| OracleOp::Numerical {
				targets, controls, ..
			}
			| OracleOp::Call {
				targets, controls, ..
			} => (targets.as_slice(), controls.as_slice()),
			OracleOp::Barrier => continue,
		};
		frame.remap(targets, controls, mapping, inherited)?;
		if let OracleOp::Call {
			body,
			adjoint: inner,
			..
		} = operation
		{
			execute_body(
				bodies,
				matrices,
				rest,
				leaf,
				*body,
				&frame.targets,
				&frame.controls,
				adjoint ^ inner,
				register,
			)?;
			continue;
		}
		leaf.remap(frame)?;
		match operation {
			OracleOp::Gate {
				forward,
				adjoint: inverse,
				..
			} => {
				let recipe = if adjoint { inverse } else { forward };
				let bound = recipe.with_zero_controls(leaf.controls.zeros.len())?;
				execute_recipe(register, &bound, &leaf.targets, &leaf.controls)?;
			}
			OracleOp::Numerical { variants, .. } => {
				let id = *variants
					.get(&leaf.profile)
					.ok_or(Error::Value("unprepared oracle control profile"))?;
				for &wire in &leaf.controls.wires {
					bounded_push(&mut leaf.targets, wire)?;
				}
				if leaf.targets.is_empty() {
					bounded_push(&mut leaf.targets, 0)?;
				}
				execute_matrix(matrices.get(id)?, register, &leaf.targets, adjoint)?;
			}
			OracleOp::Call { .. } | OracleOp::Barrier => {
				return Err(Error::Value("oracle dispatch invariant"));
			}
		}
	}
	Ok(())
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
	#[gtest]
	fn remapping_reuses_storage_and_rejects_unadmitted_growth() -> googletest::Result<()> {
		let mut frame = Frame {
			targets: reserve_vec(3)?,
			controls: reserve_vec(3)?,
		};
		let targets = frame.targets.as_ptr();
		let controls = frame.controls.as_ptr();
		for _ in 0..100 {
			frame.remap(
				&[1, 0],
				&[QuantumControl {
					qubit: 2,
					positive: false,
				}],
				&[2, 0, 1],
				&[],
			)?;
			expect_eq!(&frame.targets, &vec![0, 2]);
			expect_eq!(frame.targets.as_ptr(), targets);
			expect_eq!(frame.controls.as_ptr(), controls);
		}
		expect_true!(frame.remap(&[0, 1, 2, 0], &[], &[0, 1, 2], &[]).is_err());
		Ok(())
	}
}
