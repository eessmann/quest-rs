//! Import the finished builder's admitted schedule. Keep only provenance and
//! explicit order beside the checked program, never a second body.
#[cfg_attr(
	not(test),
	expect(dead_code, reason = "awaits retained finite builder switch")
)]
pub mod call;
#[cfg(feature = "templates")]
pub(super) mod storage;
#[cfg(test)]
pub mod tests;
use super::{Coherent, Numerical, Routine, Unitary, bytes, check, definition::Definition};
use crate::{
	Angle, GateKind, MatrixPolicy, NumericalOperator, ParameterId, QuantumPayload,
	diagnostic::ResourceKind,
	matrix::{self, UnitaryAdmission},
	quantum::{
		BoundRegion, Control, ControlState, DependencyKind, OccurrenceId, Operation,
		ProvenanceGraph, ProvenanceId, QuantumRegion, QubitId, SemanticOperation, SourceSpan,
	},
	semantic::{CompileLimits, ErrorKind, SemanticError, retained::sum},
	ssa::{
		self, CallModifiers, Captures, CoherentBody, CoherentInstruction, CoherentOperation as Op,
		LinearId, LinearType, LinearValue, PhaseTerm, RepeatCount, RoutineAngle, RoutineBody,
		RoutineProgram, Type, ValueAllocator,
	},
};
use std::{collections::BTreeMap, sync::Arc};

type Result<T> = std::result::Result<T, SemanticError>;

#[derive(Debug)]
struct Site {
	matrix_instruction: Option<usize>,
	id: OccurrenceId,
	provenance: ProvenanceId,
	source: Option<SourceSpan>,
}

/// Source correspondence for a finite definition in forward order, including
/// contributions to the global phase and finite ordering fences.
#[derive(Debug)]
pub struct FiniteHistory {
	sites: Vec<Site>,
	explicit: Vec<(OccurrenceId, OccurrenceId)>,
	graph: Arc<ProvenanceGraph>,
}

impl FiniteHistory {
	/// Source occurrences in admitted order, independent of invocation direction.
	pub fn schedule(&self) -> impl DoubleEndedIterator<Item = OccurrenceId> + '_ {
		self.sites.iter().map(|site| site.id)
	}

	#[must_use]
	pub fn explicit_edges(&self) -> &[(OccurrenceId, OccurrenceId)] {
		&self.explicit
	}

	#[must_use]
	pub fn source(&self, id: OccurrenceId) -> Option<&SourceSpan> {
		self.sites
			.iter()
			.find(|site| site.id == id)?
			.source
			.as_ref()
	}

	#[must_use]
	pub fn provenance(&self, id: OccurrenceId) -> Option<(&ProvenanceGraph, ProvenanceId)> {
		let site = self.sites.iter().find(|site| site.id == id)?;
		Some((&self.graph, site.provenance))
	}
}

impl Routine<Unitary> {
	/// Import a bound finite builder, retaining its radians and exact targets.
	/// # Errors
	/// Rejects numerical matrices, effects and exhausted construction or verification limits.
	pub fn from_bound(region: &BoundRegion, limits: CompileLimits) -> Result<Self> {
		Self::import_bound(region, None, limits)
	}

	/// Import a finished finite builder with its declared angle parameters.
	/// # Errors
	/// Rejects numerical matrices, effects and exhausted construction or verification limits.
	pub fn from_region(region: &QuantumRegion, limits: CompileLimits) -> Result<Self> {
		Self::import_region(region, None, limits)
	}
}

impl Routine<Numerical> {
	/// Check each numerical matrix of a bound finite builder under the supplied policy.
	/// # Errors
	/// Rejects effects, failed numerical checks or exhausted construction limits.
	pub fn from_bound(
		region: &BoundRegion,
		tolerance: f64,
		policy: MatrixPolicy,
		limits: CompileLimits,
	) -> Result<Self> {
		let checks = Checks::new(tolerance, policy, region.limits().max_matrix_bytes)?;
		Self::import_bound(region, Some(&checks), limits)
	}

	/// Import a finite builder, checking each numerical matrix separately.
	/// The policy covers distinct padded storage plus a single Gram buffer.
	/// No check here confers permission to use a native unitary kernel.
	/// # Errors
	/// Rejects effects, failed numerical checks or exhausted construction limits.
	pub fn from_region(
		region: &QuantumRegion,
		tolerance: f64,
		policy: MatrixPolicy,
		limits: CompileLimits,
	) -> Result<Self> {
		let checks = Checks::new(tolerance, policy, region.limits().max_matrix_bytes)?;
		Self::import_region(region, Some(&checks), limits)
	}

	/// A finite matrix occurrence with the admission used by the definition.
	/// The operator carries its own, independent optional kernel evidence.
	#[must_use]
	pub fn finite_matrix(
		&self,
		id: OccurrenceId,
	) -> Option<(&NumericalOperator, UnitaryAdmission)> {
		let position = self
			.finite_history()?
			.sites
			.iter()
			.find(|site| site.id == id)?
			.matrix_instruction?;
		let owner = &self.entry.owner;
		let RoutineBody::Coherent(body) = &owner.program().routine(self.entry.id)?.body else {
			return None;
		};
		let Op::Matrix { capture, admission } = body.instructions.get(position)?.operation else {
			return None;
		};
		let QuantumPayload::Matrix { matrix, .. } = owner.captures().quantum.get(&capture)? else {
			return None;
		};
		Some((matrix, admission))
	}
}

struct Checks {
	tolerance: f64,
	policy: MatrixPolicy,
}

impl Checks {
	fn new(tolerance: f64, policy: MatrixPolicy, limit: usize) -> Result<Self> {
		if !tolerance.is_finite() || tolerance < 0.0 {
			return Err(SemanticError::new(
				ErrorKind::Numerical,
				"invalid matrix tolerance",
			));
		}
		Ok(Self {
			tolerance,
			policy: MatrixPolicy {
				max_bytes: policy.max_bytes.min(limit),
			},
		})
	}
}

impl<K: Coherent> Routine<K> {
	fn import_bound(
		region: &BoundRegion,
		checks: Option<&Checks>,
		limits: CompileLimits,
	) -> Result<Self> {
		let count = region.instructions().len();
		check(
			ResourceKind::CompileNodes,
			region.dependencies().len(),
			limits.nodes,
		)?;
		let explicit = region
			.dependencies()
			.iter()
			.filter(|edge| edge.kind == DependencyKind::Explicit);
		let (history, limits) = FiniteHistory::reserve(
			count,
			explicit.clone().count(),
			region.provenance_arc(),
			limits,
		)?;
		let mut import = Import::new(
			region.num_qubits(),
			0,
			count,
			region
				.instructions()
				.iter()
				.filter(
					|i| matches!(i.operation(), Operation::GlobalPhase { controls, .. } if controls.is_empty()),
				)
				.count(),
			history,
			region.matrix_bytes(),
			limits,
		)?;
		import
			.history
			.explicit
			.extend(explicit.map(|edge| (edge.before, edge.after)));
		for site in region.instructions() {
			import.site(site.id, site.provenance, site.source.as_ref())?;
			import.charge(
				site.angle_target_storage_bytes()
					.map_err(|_| SemanticError::budget("bound angle storage"))?,
			)?;
			let bound = |(index, radians): (usize, f64)| RoutineAngle::Bound {
				radians,
				target: site.angle_targets().get(index).cloned().flatten(),
			};
			match site.operation() {
				Operation::Gate {
					gate,
					targets,
					controls,
				} => {
					let parameters = gate.kind().definition().parameter_count;
					import.charge(bytes::<RoutineAngle>(parameters)?)?;
					let mut angles = Vec::with_capacity(parameters);
					angles.extend(gate.parameters().enumerate().map(bound));
					import.emit(
						Op::Gate {
							gate: gate.kind(),
							angles,
						},
						targets,
						controls,
					)?;
				}
				Operation::GlobalPhase { radians, controls } => {
					import.phase(bound((0, *radians)), controls)?;
				}
				Operation::Numerical {
					matrix,
					targets,
					controls,
				} => {
					let op = import.matrix(site.id, matrix, checks)?;
					import.emit(op, targets, controls)?;
				}
				Operation::Barrier { qubits } => import.emit(Op::Fence, qubits, &[])?,
				_ => return Err(unsupported()),
			}
		}
		import.finish()
	}

	fn import_region(
		region: &QuantumRegion,
		checks: Option<&Checks>,
		limits: CompileLimits,
	) -> Result<Self> {
		let count = region.schedule().len();
		let (history, limits) = FiniteHistory::reserve(
			count,
			region.explicit_edges().len(),
			region.provenance_arc(),
			limits,
		)?;
		let mut import = Import::new(
			region.num_qubits(),
			region.parameters().len(),
			count,
			region.occurrences().iter().filter(|i| matches!(&i.operation, SemanticOperation::GlobalPhase { controls, .. } if controls.is_empty())).count(),
			history,
			region.matrix_bytes(),
			limits,
		)?;
		import
			.history
			.explicit
			.extend_from_slice(region.explicit_edges());
		let bindings = import.formals(region)?;
		for id in region.schedule() {
			let site = region
				.occurrence(*id)
				.ok_or_else(|| SemanticError::invalid("invalid finite schedule"))?;
			import.site(*id, site.provenance, site.source.as_ref())?;
			match &site.operation {
				SemanticOperation::Gate {
					gate,
					targets,
					controls,
				} => {
					let parameters = gate.kind().definition().parameter_count;
					import.charge(bytes::<RoutineAngle>(parameters)?)?;
					let mut angles = Vec::with_capacity(parameters);
					for angle in gate.angles() {
						angles.push(import.expression(angle, &bindings)?);
					}
					import.emit(
						Op::Gate {
							gate: gate.kind(),
							angles,
						},
						targets,
						controls,
					)?;
				}
				SemanticOperation::GlobalPhase { angle, controls } => {
					let angle = import.expression(angle, &bindings)?;
					import.phase(angle, controls)?;
				}
				SemanticOperation::Numerical {
					matrix,
					targets,
					controls,
				} => {
					let op = import.matrix(*id, matrix, checks)?;
					import.emit(op, targets, controls)?;
				}
				SemanticOperation::Barrier { qubits } => import.emit(Op::Fence, qubits, &[])?,
				_ => return Err(unsupported()),
			}
		}
		drop(bindings);
		import.finish()
	}
}

fn unsupported() -> SemanticError {
	SemanticError::new(
		ErrorKind::Capability,
		"finite operation is not permitted in this routine kind",
	)
}

fn angle_error(error: &crate::angle::Error) -> SemanticError {
	SemanticError::new(ErrorKind::Numerical, error.to_string())
}

impl FiniteHistory {
	pub(crate) const fn storage_work(&self) -> usize {
		self.sites.len()
	}

	pub(crate) fn retained_bytes(&self) -> Result<usize> {
		let metadata = sum([
			size_of::<Self>(),
			size_of::<[usize; 2]>(),
			bytes::<Site>(self.sites.capacity())?,
			bytes::<(OccurrenceId, OccurrenceId)>(self.explicit.capacity())?,
			self.graph
				.retained_bytes()
				.map_err(|_| SemanticError::budget("finite history"))?,
		])?;
		self.sites
			.iter()
			.filter_map(|site| site.source.as_ref())
			.try_fold(metadata, |total, source| {
				sum([total, size_of::<[usize; 2]>(), source.source().len()])
			})
	}

	fn reserve(
		count: usize,
		edges: usize,
		graph: &Arc<ProvenanceGraph>,
		mut limits: CompileLimits,
	) -> Result<(Self, CompileLimits)> {
		check(
			ResourceKind::CompileNodes,
			sum([count, edges])?,
			limits.nodes,
		)?;
		let history = sum([
			bytes::<Site>(count)?,
			bytes::<(OccurrenceId, OccurrenceId)>(edges)?,
			size_of::<Self>(),
			size_of::<[usize; 2]>(),
			graph
				.retained_bytes()
				.map_err(|_| SemanticError::budget("routine history"))?,
		])?;
		limits.storage_bytes = subtract(limits.storage_bytes, history)?;
		Ok((
			Self {
				sites: Vec::with_capacity(count),
				explicit: Vec::with_capacity(edges),
				graph: Arc::clone(graph),
			},
			limits,
		))
	}
}

struct Import<'a> {
	calls: call::Imports<'a>,
	program: RoutineProgram,
	body: CoherentBody,
	values: ValueAllocator,
	history: FiniteHistory,
	remaining: usize,
	matrix_bytes: usize,
	remaining_matrix_work: usize,
	remaining_nodes: usize,
	payloads: BTreeMap<usize, QuantumPayload>,
	limits: CompileLimits,
}

impl Import<'_> {
	fn new(
		width: usize,
		angles: usize,
		count: usize,
		phases: usize,
		history: FiniteHistory,
		matrix_bytes: usize,
		limits: CompileLimits,
	) -> Result<Self> {
		check(ResourceKind::Qubits, width, limits.qubits)?;
		// Each site occupies exactly one phase term or one instruction.
		// Include the temporary map of fresh formal angle leaves.
		let instructions = count
			.checked_sub(phases)
			.ok_or_else(|| SemanticError::invalid("invalid phase count"))?;
		let remaining = subtract(
			limits.storage_bytes,
			sum([
				matrix_bytes,
				Definition::storage(width, angles, instructions, phases)?,
				bytes::<[u8; 2048]>(angles)?,
			])?,
		)?;
		let Definition {
			program,
			body,
			values,
		} = Definition::new(width, angles, instructions, phases, limits)?;
		Ok(Self {
			calls: call::Imports::default(),
			program,
			body,
			values,
			history,
			remaining,
			limits,
			matrix_bytes,
			// The input and one Gram matrix need at least 32 bytes per cell.
			// Debit each actual operation before attempting the product.
			remaining_matrix_work: (limits.storage_bytes / 32)
				.isqrt()
				.saturating_pow(3)
				.saturating_mul(16)
				.saturating_mul(count),
			remaining_nodes: limits
				.nodes
				.checked_sub(count)
				.ok_or_else(|| SemanticError::budget("routine nodes"))?,
			payloads: BTreeMap::new(),
		})
	}

	fn charge(&mut self, bytes: usize) -> Result<()> {
		self.remaining = subtract(self.remaining, bytes)?;
		Ok(())
	}

	fn site(
		&mut self,
		id: OccurrenceId,
		provenance: ProvenanceId,
		source: Option<&SourceSpan>,
	) -> Result<()> {
		if let Some(source) = source {
			let bytes = sum([source.source().len(), size_of::<[usize; 2]>()])?;
			self.charge(bytes)?;
			self.limits.storage_bytes = subtract(self.limits.storage_bytes, bytes)?;
		}
		self.history.sites.push(Site {
			matrix_instruction: None,
			id,
			provenance,
			source: source.cloned(),
		});
		Ok(())
	}

	fn formals(&mut self, region: &QuantumRegion) -> Result<BTreeMap<ParameterId, Angle>> {
		let mut bindings = BTreeMap::new();
		for (id, name) in region.parameters() {
			self.charge(name.len())?;
			let slot = self.program.slot_id(id.index());
			self.program
				.slots
				.get_mut(id.index())
				.ok_or_else(|| SemanticError::invalid("missing angle slot"))?
				.name
				.push_str(name);
			bindings.insert(
				id,
				Angle::parameter(self.program.angle_parameter(slot)?)
					.map_err(|error| angle_error(&error))?,
			);
		}
		Ok(bindings)
	}

	fn expression(
		&mut self,
		angle: &Angle,
		bindings: &BTreeMap<ParameterId, Angle>,
	) -> Result<RoutineAngle> {
		let nodes = usize::try_from(
			angle
				.equivalence_work_estimate()
				.map_err(|error| angle_error(&error))?,
		)
		.map_err(|_| SemanticError::budget("routine angle work"))?;
		self.remaining_nodes = self
			.remaining_nodes
			.checked_sub(nodes)
			.ok_or_else(|| SemanticError::budget("routine angle nodes"))?;
		// Admit traversal scratch before sizing the exact source. Substitution
		// only renames leaves and cannot multiply the expression.
		let scratch = bytes::<[u8; 512]>(nodes)?;
		check(ResourceKind::StorageBytes, scratch, self.remaining)?;
		let heap = angle
			.retained_bytes()
			.map_err(|error| angle_error(&error))?;
		self.charge(heap)?;
		check(
			ResourceKind::StorageBytes,
			sum([heap, heap, scratch])?,
			self.remaining,
		)?;
		Ok(RoutineAngle::Expression(
			angle
				.substitute(bindings, self.program.angle_owner)
				.map_err(|error| angle_error(&error))?,
		))
	}

	fn matrix(
		&mut self,
		id: OccurrenceId,
		matrix: &NumericalOperator,
		checks: Option<&Checks>,
	) -> Result<Op> {
		let checks = checks.ok_or_else(unsupported)?;
		// Map node, including the possible first root and an empty Arc header.
		self.charge(bytes::<(usize, QuantumPayload)>(16)?)?;
		let gram = checks
			.policy
			.check(matrix.dimension(), 1)
			.map_err(|error| matrix_error(&error))?;
		check(
			ResourceKind::StorageBytes,
			sum([self.matrix_bytes, gram])?,
			checks.policy.max_bytes,
		)?;
		check(ResourceKind::StorageBytes, gram, self.remaining)?;
		let work = matrix
			.dimension()
			.checked_pow(3)
			.and_then(|n| n.checked_mul(16))
			.ok_or_else(|| SemanticError::budget("matrix work overflow"))?;
		self.remaining_matrix_work = self
			.remaining_matrix_work
			.checked_sub(work)
			.ok_or_else(|| SemanticError::budget("matrix admission work"))?;
		let admission = matrix
			.check_unitary(checks.tolerance, checks.policy)
			.map_err(|error| matrix_error(&error))?;
		// Payload keys change when linking. Instruction positions within a
		// finite definition remain in the original admitted order.
		let site = self
			.history
			.sites
			.last_mut()
			.ok_or_else(|| SemanticError::invalid("missing finite site"))?;
		site.matrix_instruction = Some(self.body.instructions.len());
		let capture = id.index();
		self.payloads.insert(
			capture,
			QuantumPayload::Matrix {
				matrix: matrix.clone(),
				control_states: Arc::default(),
			},
		);
		Ok(Op::Matrix { capture, admission })
	}

	fn phase(&mut self, angle: RoutineAngle, controls: &[Control]) -> Result<()> {
		if !controls.is_empty() {
			self.charge(size_of::<RoutineAngle>())?;
			return self.emit(
				Op::Gate {
					gate: GateKind::GlobalPhase,
					angles: vec![angle],
				},
				&[],
				controls,
			);
		}
		self.body.phase.push(PhaseTerm {
			before_instruction: self.body.instructions.len(),
			angle,
			adjoint: false,
			repeat: RepeatCount::ONE,
			span: None,
		});
		Ok(())
	}

	fn emit(&mut self, operation: Op, targets: &[QubitId], controls: &[Control]) -> Result<()> {
		self.emit_modified(operation, targets, controls, false, RepeatCount::ONE)
	}

	fn emit_modified(
		&mut self,
		operation: Op,
		targets: &[QubitId],
		controls: &[Control],
		adjoint: bool,
		repeat: RepeatCount,
	) -> Result<()> {
		let count = sum([targets.len(), controls.len()])?;
		self.charge(sum([
			bytes::<LinearId>(count)?,
			bytes::<LinearValue>(count)?,
			bytes::<ControlState>(controls.len())?,
		])?)?;
		let mut linear_operands = Vec::with_capacity(count);
		let mut linear_results = Vec::with_capacity(count);
		for wire in targets
			.iter()
			.copied()
			.chain(controls.iter().map(|c| c.qubit()))
		{
			let current = self
				.body
				.linear_outputs
				.get_mut(wire.index())
				.ok_or_else(|| SemanticError::invalid("invalid finite wire"))?;
			let next = self.values.allocate_linear(LinearType::Qubit)?;
			linear_operands.push(*current);
			*current = next.id;
			linear_results.push(next);
		}
		self.body.instructions.push(CoherentInstruction {
			operation,
			linear_operands,
			linear_results,
			modifiers: CallModifiers {
				controls: controls.iter().map(|c| c.state()).collect(),
				adjoint,
				repeat,
			},
			span: None,
		});
		Ok(())
	}

	fn finish<K: Coherent>(mut self) -> Result<Routine<K>> {
		if !self.payloads.is_empty() || !self.calls.is_empty() {
			self.charge(const { size_of::<Captures>() + 256 })?;
		}
		let id = self.program.entry;
		self.program.routines.push(ssa::Routine {
			id,
			name: String::new(),
			parameters: self.program.slots.iter().map(|slot| slot.id).collect(),
			result: Type::Void,
			kind: K::KIND,
			body: RoutineBody::Coherent(self.body),
		});
		let mut routine = if self.calls.is_empty() && self.payloads.is_empty() {
			Routine::<K>::from_verified(&self.program.verify(self.limits)?, id)?
		} else {
			let captures = Captures {
				quantum: Arc::new(self.payloads),
				..Captures::default()
			};
			if self.calls.is_empty() {
				let checked = self.program.verify_with_captures(captures, self.limits)?;
				Routine::<K>::from_verified(&checked, id)?
			} else {
				let limits = CompileLimits {
					nodes: self.remaining_nodes,
					..self.limits
				};
				self.calls.link(&self.program, &captures, limits)?
			}
		};
		routine.entry.history = Some(Arc::new(self.history));
		Ok(routine)
	}
}

fn subtract(remaining: usize, bytes: usize) -> Result<usize> {
	remaining.checked_sub(bytes).ok_or_else(|| {
		SemanticError::limit(
			ResourceKind::StorageBytes,
			bytes,
			remaining,
			"finite routine storage",
		)
	})
}

fn matrix_error(error: &matrix::Error) -> SemanticError {
	match error {
		matrix::Error::Budget(message) => SemanticError::budget(message),
		_ => SemanticError::new(ErrorKind::Numerical, error.to_string()),
	}
}
