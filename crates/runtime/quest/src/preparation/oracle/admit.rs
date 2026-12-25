//! Admission of discovered oracle bodies into ledger requests and dispatch cache.
use super::OracleBodies;
use super::dispatch::{Frame, Leaf, OracleCache, OracleOp};
use crate::preparation::ledger::{Budget, GateRequests, Kind, MatrixId};
use crate::{
	Error, Result,
	execution::{NativeControls, control_profile, quantum_controls},
	values::reserve_vec,
};
use quest_compile::{
	GateAction, NumericalOperator, Operation, OracleFragment, language::vm::QuantumControl,
};
use std::collections::{BTreeMap, BTreeSet};

impl OracleBodies {
	/// Request every body's matrix variants under every profile it is reached by,
	/// charge its ops and frames, and build its Rust dispatch. Nothing native.
	pub(in crate::preparation) fn admit(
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
				let (op, ids) =
					self.admit_operation(operation, profiles, budget, gates, &mut matrix)?;
				used.extend(ids);
				operations.push(op);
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
		Ok(OracleCache::new(
			used.len(),
			bodies,
			frames,
			Leaf {
				targets: reserve_vec(width)?,
				profile: reserve_vec(width)?,
				controls: NativeControls::with_capacity(width, false)?,
			},
		))
	}
	fn admit_operation(
		&self,
		operation: &Operation,
		profiles: &BTreeMap<Vec<bool>, usize>,
		budget: &mut Budget,
		gates: &mut GateRequests<'_>,
		matrix: &mut impl FnMut(&NumericalOperator, &[bool], &mut Budget) -> Result<MatrixId>,
	) -> Result<(OracleOp, Vec<MatrixId>)> {
		let mut used = Vec::new();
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
		let op = match operation {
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
					used.push(id);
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
		};
		Ok((op, used))
	}
}
