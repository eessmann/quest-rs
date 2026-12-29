//! Translate definitions in dependency order. Never inspect the dense answers or fixture inputs.
use super::routines::{Action, Operation, Routine as Definition};
use quest_compile::{
	__macro_support::{Invocation, invoke},
	Angle, ControlState, LanguageError, MatrixPolicy, Numerical, NumericalOperator, QuantumPayload,
	Routine, Unitary,
	language::{
		GateKind,
		semantic::CompileLimits,
		ssa::{
			self, CallModifiers, Captures, CoherentBody, CoherentInstruction,
			CoherentOperation as Op, Interface, LinearType, PhaseTerm, RepeatCount, RoutineAngle,
			RoutineBinding, RoutineBody, RoutineKind, RoutineProgram, Slot, Type,
			VerifiedRoutineProgram,
		},
	},
};

type Result<T> = std::result::Result<T, LanguageError>;

/// Low spectators belong only to the source caller. The routine and all
/// its internal wire orders are identical across the supported widths.
pub fn caller(definitions: &[Definition], spectators: usize) -> Result<Invocation> {
	let checked = verify(definitions)?;
	let entry = checked.program().entry;
	let width = definitions
		.last()
		.ok_or(LanguageError::Unsupported("missing fixture entry"))?
		.width;
	match (width, spectators) {
		(2, 0 | 1) => {
			let routine = Routine::<Unitary>::from_verified(&checked, entry)?;
			if spectators == 0 {
				invoke! {
					routine step[2] = ${routine};
					qubit[2] q; step q[0], q[1];
					output int answer = 6 * 7;
				}
			} else {
				invoke! {
					routine step[2] = ${routine};
					qubit[3] q; step q[1], q[2];
					output int answer = 6 * 7;
				}
			}
		}
		(3, 0) => {
			let routine = Routine::<Unitary>::from_verified(&checked, entry)?;
			invoke! {
				routine step[3] = ${routine};
				qubit[3] q; step q[0], q[1], q[2];
				output int answer = 6 * 7;
			}
		}
		(4, 0..=2) => {
			let routine = Routine::<Numerical>::from_verified(&checked, entry)?;
			if spectators == 0 {
				invoke! {
					routine step[4] = ${routine};
					qubit[4] q; step q[0], q[1], q[2], q[3];
					output int answer = 6 * 7;
				}
			} else if spectators == 1 {
				invoke! {
					routine step[4] = ${routine};
					qubit[5] q; step q[1], q[2], q[3], q[4];
					output int answer = 6 * 7;
				}
			} else {
				invoke! {
					routine step[4] = ${routine};
					qubit[6] q; step q[2], q[3], q[4], q[5];
					output int answer = 6 * 7;
				}
			}
		}
		_ => Err(LanguageError::Unsupported(
			"fixture width and spectator count",
		)),
	}
}

fn verify(definitions: &[Definition]) -> Result<VerifiedRoutineProgram> {
	let limits = CompileLimits::default();
	let slots = definitions.iter().map(|def| def.width).sum();
	let mut program = RoutineProgram::with_capacity(definitions.len(), 0, slots, limits)?;
	let mut values = program.value_allocator(limits)?;
	let mut quantum = std::collections::BTreeMap::new();
	for def in definitions {
		let id = program.routine_id(program.routines.len());
		let mut parameters = vec![];
		let mut body = CoherentBody::default();
		for wire in 0..def.width {
			let slot = program.slot_id(program.slots.len());
			program.slots.push(Slot {
				id: slot,
				region: id,
				name: format!("q{wire}"),
				ty: Type::Qubit(1),
				mutable: true,
				interface: Interface::Parameter,
				reference: true,
			});
			parameters.push(slot);
			body.linear_arguments
				.push(values.allocate_linear(LinearType::Qubit)?);
		}
		body.linear_arguments
			.push(values.allocate_linear(LinearType::Order)?);
		body.linear_outputs = body.linear_arguments.iter().map(|v| v.id).collect();
		if def.phase_quarters != 0 {
			body.phase.push(PhaseTerm {
				before_instruction: 0,
				angle: RoutineAngle::Expression(Angle::pi(i64::from(def.phase_quarters), 4)?),
				adjoint: false,
				repeat: RepeatCount::ONE,
				span: None,
			});
		}
		let mut kind = RoutineKind::Unitary;
		for item in &def.body {
			let (operation, matrix) = translate(&program, item, quantum.len())?;
			if let Some(payload) = matrix {
				quantum.insert(quantum.len(), payload);
				kind = RoutineKind::Numerical;
			}
			for child in operation.bindings() {
				if program
					.routine(child.routine)
					.ok_or(LanguageError::Unsupported("fixture dependency order"))?
					.kind
					== RoutineKind::Numerical
				{
					kind = RoutineKind::Numerical;
				}
			}
			let mut linear_operands = vec![];
			let mut linear_results = vec![];
			for &wire in item
				.targets
				.iter()
				.chain(item.controls.iter().map(|(q, _)| q))
			{
				let next = values.allocate_linear(LinearType::Qubit)?;
				let current = body
					.linear_outputs
					.get_mut(wire)
					.ok_or(LanguageError::Unsupported("fixture wire"))?;
				linear_operands.push(std::mem::replace(current, next.id));
				linear_results.push(next);
			}
			body.instructions.push(CoherentInstruction {
				operation,
				modifiers: modifiers(item)?,
				linear_operands,
				linear_results,
				span: None,
			});
		}
		program.routines.push(ssa::Routine {
			id,
			name: format!("r{}", id.index()),
			parameters,
			result: Type::Void,
			kind,
			body: RoutineBody::Coherent(body),
		});
		program.entry = id;
	}
	let captures = Captures {
		quantum: quantum.into(),
		..Captures::default()
	};
	Ok(program.verify_with_captures(captures, limits)?)
}

fn modifiers(item: &Operation) -> Result<CallModifiers> {
	let controls = item
		.controls
		.iter()
		.map(|&(_, sign)| {
			if sign {
				ControlState::One
			} else {
				ControlState::Zero
			}
		})
		.collect();
	let (adjoint, repeat) = match item.action {
		Action::Call {
			adjoint, repeats, ..
		} => (adjoint, RepeatCount::ONE.checked_mul(usize::from(repeats))?),
		_ => (false, RepeatCount::ONE),
	};
	Ok(CallModifiers {
		controls,
		adjoint,
		repeat,
	})
}

fn translate(
	program: &RoutineProgram,
	item: &Operation,
	capture: usize,
) -> Result<(Op, Option<QuantumPayload>)> {
	let bind = |index, width| RoutineBinding {
		routine: program.routine_id(index),
		wires: (0..width).collect(),
		angles: vec![],
	};
	let width = item.targets.len();
	let gate = |gate| Op::Gate {
		gate,
		angles: vec![],
	};
	let op = match item.action {
		Action::X => gate(GateKind::X),
		Action::H => gate(GateKind::H),
		Action::S => gate(GateKind::S),
		Action::Call { routine, .. } => Op::Call(bind(routine, width)),
		Action::Select { zero, one } => {
			let selector = width
				.checked_sub(1)
				.ok_or(LanguageError::Unsupported("missing fixture selector"))?;
			Op::Select {
				selector,
				zero: bind(zero, selector),
				one: bind(one, selector),
			}
		}
		Action::Conjugation { outside, middle } => Op::Conjugation {
			outside: bind(outside, width),
			middle: bind(middle, width),
		},
		Action::Numerical(rows) => {
			let policy = MatrixPolicy::default();
			let view = faer::MatRef::from_row_major_slice(rows.as_flattened(), 2, 2);
			let matrix = NumericalOperator::from_view(view, policy)?;
			// Checking the numerical routine supplies no native kernel evidence.
			let admission = matrix.check_unitary(1e-13, policy)?;
			let payload = QuantumPayload::Matrix {
				matrix,
				control_states: [].into(),
			};
			return Ok((Op::Matrix { capture, admission }, Some(payload)));
		}
	};
	Ok((op, None))
}
