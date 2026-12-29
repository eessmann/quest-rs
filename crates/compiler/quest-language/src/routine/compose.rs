//! Bind each child's arguments in order, then verify the linked definition.
use super::{
	Coherent, Routine, Unitary, bytes, check,
	definition::Definition,
	link::{Import, link},
};
use crate::{
	Angle,
	diagnostic::ResourceKind,
	semantic::{CompileLimits, ErrorKind, SemanticError, retained::sum},
	ssa::{
		self, CallModifiers, Captures, CoherentInstruction, CoherentOperation, LinearId,
		LinearType, LinearValue, RoutineAngle, RoutineBinding, RoutineBody, Type,
	},
};

type Result<T> = std::result::Result<T, SemanticError>;

impl<K: Coherent> Routine<K> {
	/// Apply `outside`, then this routine, then the inverse of `outside`.
	/// Both use the same wires and angles in positional order. Controls on
	/// the resulting routine apply only to the middle.
	///
	/// ```compile_fail,E0308
	/// use quest_language::{Numerical, Routine};
	/// fn invalid(gate: Routine<Numerical>) {
	///     let _ = gate.conjugated_by(&gate, Default::default());
	/// }
	/// ```
	/// ```compile_fail,E0599
	/// use quest_language::{Effectful, Routine, Unitary};
	/// fn invalid(middle: Routine<Effectful>, outside: Routine<Unitary>) {
	///     let _ = middle.conjugated_by(&outside, Default::default());
	/// }
	/// ```
	///
	/// # Errors
	/// Rejects mismatched interfaces and exhausted construction or verification limits.
	pub fn conjugated_by(&self, outside: &Routine<Unitary>, limits: CompileLimits) -> Result<Self> {
		Self::compose(
			outside,
			self,
			self.num_qubits(),
			limits,
			|outside, middle| CoherentOperation::Conjugation { outside, middle },
		)
	}

	/// Run this routine on selector zero and `one` on selector one.
	/// The selector follows all shared wires, including child controls.
	/// Both arms take the same angles in order. The result is unitary
	/// only when both arms are unitary.
	///
	/// ```compile_fail,E0277
	/// use quest_language::{Effectful, Routine, Unitary};
	/// fn invalid(zero: Routine<Unitary>, one: Routine<Effectful>) {
	///     let _ = zero.select(&one, Default::default());
	/// }
	/// ```
	/// ```compile_fail,E0599
	/// use quest_language::{Effectful, Routine, Unitary};
	/// fn invalid(zero: Routine<Effectful>, one: Routine<Unitary>) {
	///     let _ = zero.select(&one, Default::default());
	/// }
	/// ```
	///
	/// # Errors
	/// Rejects mismatched interfaces and exhausted construction or verification limits.
	pub fn select<One: Coherent>(
		&self,
		one: &Routine<One>,
		limits: CompileLimits,
	) -> Result<Routine<K::SelectedWith<One>>> {
		let selector = self.num_qubits();
		Routine::compose(self, one, sum([selector, 1])?, limits, |zero, one| {
			CoherentOperation::Select {
				selector,
				zero,
				one,
			}
		})
	}

	// A handle's controls are always a final suffix, so they do not
	// change the positions of its declared angles.
	fn angle_positions(&self) -> Result<impl Iterator<Item = usize> + '_> {
		let source = self.entry.owner.program();
		let signature = source
			.routine(self.entry.id)
			.ok_or_else(|| SemanticError::invalid("unknown composition child"))?;
		Ok(signature
			.parameters
			.iter()
			.enumerate()
			.filter_map(|(index, id)| {
				let slot = source.slots.get(id.index())?;
				matches!(slot.ty, Type::Scalar(_)).then_some(index)
			}))
	}

	fn compose<L: Coherent, R: Coherent>(
		left: &Routine<L>,
		right: &Routine<R>,
		width: usize,
		limits: CompileLimits,
		operation: impl FnOnce(RoutineBinding, RoutineBinding) -> CoherentOperation,
	) -> Result<Self> {
		let wires = left.num_qubits();
		let angles = left.num_angles();
		if wires != right.num_qubits() {
			return Err(SemanticError::new(
				ErrorKind::Type,
				"routine wire counts differ",
			));
		}
		if angles != right.num_angles() {
			return Err(SemanticError::new(
				ErrorKind::Type,
				"routine angle counts differ",
			));
		}
		// A definition, one instruction, one order token, the incoming and
		// outgoing wires, and both complete positional argument lists.
		let work = sum([3, width, width, wires, wires, angles, angles])?;
		let nodes = limits.nodes.checked_sub(work).ok_or_else(|| {
			SemanticError::limit(
				ResourceKind::CompileNodes,
				work,
				limits.nodes,
				"routine composition",
			)
		})?;
		// The linker admits this candidate again alongside both live inputs.
		// Allow one symbolic leaf and its backing allocations per angle use.
		let binding = sum([bytes::<usize>(wires)?, bytes::<[u8; 2048]>(angles)?])?;
		let storage = sum([
			Definition::storage(width, angles, 1, 0)?,
			bytes::<LinearId>(width)?,
			bytes::<LinearValue>(width)?,
			binding,
			binding,
			size_of::<Captures>(),
			// Three Arc headers and two empty maps in the local capture bank.
			size_of::<[usize; 12]>(),
		])?;
		check(ResourceKind::StorageBytes, storage, limits.storage_bytes)?;
		let Definition {
			mut program,
			mut body,
			mut values,
		} = Definition::new(width, angles, 1, 0, limits)?;
		let mut actuals = Vec::with_capacity(angles);
		for position in 0..angles {
			let name = program.angle_parameter(program.slot_id(position))?;
			actuals.push(RoutineAngle::Expression(
				Angle::parameter(name).map_err(|_| SemanticError::budget("composition angle"))?,
			));
		}
		let first = RoutineBinding {
			routine: program.routine_id(1),
			wires: (0..wires).collect(),
			angles: actuals,
		};
		let second = RoutineBinding {
			routine: program.routine_id(2),
			..first.clone()
		};
		let imports = [
			Import::new(first.routine, left),
			Import::new(second.routine, right),
		];
		let operation = operation(first, second);
		let imports = if matches!(operation, CoherentOperation::Select { .. })
			&& left.angle_positions()?.ne(right.angle_positions()?)
		{
			imports.map(Import::angles_first)
		} else {
			imports
		};
		let mut linear_operands = Vec::with_capacity(width);
		let mut linear_results = Vec::with_capacity(width);
		// Leave the trailing order token untouched.
		for output in body.linear_outputs.iter_mut().take(width) {
			linear_operands.push(*output);
			let next = values.allocate_linear(LinearType::Qubit)?;
			*output = next.id;
			linear_results.push(next);
		}
		body.instructions.push(CoherentInstruction {
			operation,
			modifiers: CallModifiers::default(),
			linear_operands,
			linear_results,
			span: None,
		});
		program.routines.push(ssa::Routine {
			id: program.entry,
			name: String::new(),
			parameters: program.slots.iter().map(|slot| slot.id).collect(),
			kind: K::KIND,
			body: RoutineBody::Coherent(body),
			result: Type::Void,
		});
		let linked = link(
			&program,
			&Captures::default(),
			&imports,
			CompileLimits { nodes, ..limits },
		)?;
		linked.routine(linked.verified().program().entry)
	}
}
