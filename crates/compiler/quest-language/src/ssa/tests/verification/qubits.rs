use super::*;
#[gtest]
fn static_takes_preserve_slots_and_reject_reuse_loss_or_forged_types() -> Result<()> {
	use crate::GateKind;
	let ids = Ids(ProgramId::fresh()?);
	let qubit = |i| ids.def(i, LinearType::Qubit);
	let out = ids.def(
		3,
		LinearType::Register {
			width: 64,
			out: vec![63, 1],
		},
	);
	let gate = K::Gate {
		gate: GateKind::Cx,
		arguments: vec![],
		modifiers: vec![],
	};
	let valid = ids.program(
		&[64, 64],
		vec![
			ids.allocate(0, ids.register(1, 64)),
			ids.allocate(1, ids.register(2, 64)),
			ids.op(
				K::Take {
					indices: vec![63, 1],
				},
				&[1],
				vec![out, qubit(4), qubit(5)],
			),
			ids.op(gate, &[4, 5], vec![qubit(6000), qubit(7)]),
			ids.op(K::Put, &[3, 6000, 7], vec![ids.register(8, 64)]),
		],
		&[8, 2, 0],
	);
	valid.clone().verify(CompileLimits::default())?;
	for case in 0..15 {
		let mut broken = valid.clone();
		let block = entry(&mut broken)?;
		let [first, _, take, gate, put] = block.instructions.as_mut_slice() else {
			return fail!("missing take");
		};
		match case {
			0 => gate.linear_operands = vec![ids.linear(4); 2],
			1 => put.linear_operands = vec![ids.linear(3), ids.linear(7), ids.linear(6000)],
			2 => put.linear_operands = vec![ids.linear(3), ids.linear(6000)],
			3 => gate.linear_results = vec![qubit(6000), qubit(6000)],
			4 => gate.linear_results = vec![qubit(4), qubit(7)],
			5 => first.linear_results = vec![ids.register(1, 1)],
			6 => gate.linear_operands = vec![ids.linear(6000), ids.linear(5)],
			7 => {
				take.kind = K::Take {
					indices: vec![63, 63],
				}
			}
			8 => {
				take.kind = K::Take {
					indices: vec![64, 1],
				}
			}
			9 => {
				take.kind = K::Take {
					indices: vec![1, 63],
				}
			}
			10 => block.linear_outputs = vec![ids.linear(2), ids.linear(8), ids.linear(0)],
			11 => block.linear_outputs = vec![ids.linear(8), ids.linear(0)],
			12 => gate.linear_operands = vec![Ids(ProgramId::fresh()?).linear(4), ids.linear(5)],
			13 => gate.linear_operands = vec![ids.linear(4), ids.linear(usize::MAX)],
			_ => {
				block.instructions.pop();
				block.linear_outputs = vec![ids.linear(3), ids.linear(2), ids.linear(0)];
			}
		}
		verify_true!(broken.verify(CompileLimits::default()).is_err())?;
	}
	Ok(())
}

#[gtest]
fn checked_groups_restore_only_their_own_results_after_one_matching_operation() -> Result<()> {
	use crate::{GateKind, ssa::GateModifier};
	let ids = Ids(ProgramId::fresh()?);
	let qubit = |i| ids.def(i, LinearType::Qubit);
	let held = |i| ids.def(i, LinearType::Held { width: 4, count: 1 });
	let selection = |register, index| Check::Selection {
		register,
		indices: vec![ids.value(index)],
	};
	let take = Instruction {
		order: Some(ids.order(0, 7)),
		..ids.op(
			K::CheckedTake {
				checks: vec![Check::Power(ids.value(1)), selection(0, 1), selection(1, 2)],
			},
			&[1, 2],
			vec![held(3), held(4), qubit(5), qubit(6)],
		)
	};
	let gate = K::Gate {
		gate: GateKind::Cx,
		arguments: vec![],
		modifiers: vec![GateModifier::Power(ids.value(1))],
	};
	let valid = ids.program(
		&[4, 4],
		vec![
			ids.allocate(0, ids.register(1, 4)),
			ids.allocate(1, ids.register(2, 4)),
			ids.constant(1, ScalarValue::parse_number("0")?),
			ids.constant(2, ScalarValue::parse_number("-1")?),
			take,
			ids.constant(3, ScalarValue::boolean(true)),
			ids.op(gate, &[5, 6], vec![qubit(8), qubit(9)]),
			ids.op(
				K::PutHeld,
				&[3, 4, 8, 9],
				vec![ids.register(10, 4), ids.register(11, 4)],
			),
		],
		&[10, 11, 7],
	);
	valid.clone().verify(CompileLimits::default())?;
	for case in 0..12 {
		let mut broken = valid.clone();
		let block = entry(&mut broken)?;
		let [.., take, _, gate, put] = block.instructions.as_mut_slice() else {
			return fail!("missing group");
		};
		let K::CheckedTake { checks } = &mut take.kind else {
			return fail!("missing checked take");
		};
		match case {
			0 => {
				checks.pop();
			}
			1 => checks.push(selection(usize::MAX, 1)),
			2 => checks.reverse(),
			3 => *checks = vec![Check::Power(ids.value(2)), selection(0, 1), selection(1, 2)],
			4 => *checks = vec![Check::Power(ids.value(1)), selection(0, 1), selection(0, 2)],
			5 => gate.linear_operands.reverse(),
			6 => {
				put.linear_operands = vec![3, 4, 9, 8]
					.into_iter()
					.map(|i| ids.linear(i))
					.collect();
			}
			7 => {
				put.linear_operands = vec![4, 3, 8, 9]
					.into_iter()
					.map(|i| ids.linear(i))
					.collect();
			}
			8 => {
				take.linear_results = vec![
					held(3),
					ids.def(4, LinearType::Held { width: 4, count: 2 }),
					qubit(5),
					qubit(6),
				];
			}
			9 => {
				put.linear_operands = vec![3, 4, 5, 6]
					.into_iter()
					.map(|i| ids.linear(i))
					.collect();
			}
			10 => {
				gate.kind = K::Gate {
					gate: GateKind::X,
					arguments: vec![],
					modifiers: vec![GateModifier::Power(ids.value(1))],
				};
				gate.linear_operands.pop();
				gate.linear_results.pop();
				put.linear_operands = vec![3, 4, 8, 6]
					.into_iter()
					.map(|i| ids.linear(i))
					.collect();
			}
			_ => {
				put.linear_operands = vec![3, 4, 5, 6]
					.into_iter()
					.map(|i| ids.linear(i))
					.collect();
				block
					.instructions
					.retain(|op| !matches!(op.kind, K::Gate { .. }));
			}
		}
		verify_true!(broken.verify(CompileLimits::default()).is_err())?;
	}
	Ok(())
}

#[gtest]
fn wires_match_broadcast_controls_barriers_payloads_and_measurement_width() -> Result<()> {
	use crate::{GateKind, classical::Width, ssa::GateModifier};
	let ids = Ids(ProgramId::fresh()?);
	let q = |i| ids.def(i, LinearType::Qubit);
	let reg = |i| ids.register(i, 4);
	let gate = K::Gate {
		gate: GateKind::X,
		arguments: vec![],
		modifiers: vec![GateModifier::Control {
			positive: true,
			count: 1,
		}],
	};
	let valid = ids.program(
		&[1, 4],
		vec![
			ids.allocate(0, q(1)),
			ids.allocate(1, reg(2)),
			ids.op(gate, &[1, 2], vec![q(3), reg(4)]),
			ids.op(K::Payload { capture: 42 }, &[3], vec![q(5)]),
			ids.op(K::Barrier { all: true }, &[5, 4], vec![q(6), reg(7)]),
			Instruction {
				order: Some(ids.order(0, 9)),
				results: vec![Value {
					id: ids.value(1),
					ty: Type::Scalar(ScalarType::Bit(Width::new(4)?)),
				}],
				..ids.op(K::Measure, &[7], vec![reg(8)])
			},
			Instruction {
				order: Some(ids.order(9, 11)),
				..ids.op(K::Reset, &[6], vec![q(10)])
			},
		],
		&[10, 8, 11],
	);
	valid.clone().verify(CompileLimits::default())?;
	for case in 0..9 {
		let mut broken = valid.clone();
		let block = entry(&mut broken)?;
		let [_, _, gate, payload, barrier, measure, reset] = block.instructions.as_mut_slice()
		else {
			return fail!("missing op");
		};
		match case {
			0 => {
				gate.kind = K::Gate {
					gate: GateKind::X,
					arguments: vec![],
					modifiers: vec![],
				}
			}
			1 => {
				gate.kind = K::Gate {
					gate: GateKind::X,
					arguments: vec![],
					modifiers: vec![GateModifier::Control {
						positive: true,
						count: usize::MAX,
					}],
				}
			}
			2 => {
				gate.kind = K::Gate {
					gate: GateKind::Rx,
					arguments: vec![],
					modifiers: vec![GateModifier::Control {
						positive: true,
						count: 1,
					}],
				}
			}
			3 => {
				barrier.linear_operands.pop();
				barrier.linear_results.pop();
				measure.linear_operands = vec![ids.linear(4)];
			}
			4 => {
				measure.results = vec![Value {
					id: ids.value(1),
					ty: Type::Scalar(ScalarType::Bit(Width::new(1)?)),
				}];
			}
			5 => barrier.kind = K::Payload { capture: 55 },
			6 => payload.linear_results = vec![reg(5)],
			7 => {
				reset.linear_operands.clear();
				reset.linear_results.clear();
				block.linear_outputs = vec![ids.linear(6), ids.linear(8), ids.linear(11)];
			}
			_ => barrier.kind = K::Reset,
		}
		verify_true!(broken.verify(CompileLimits::default()).is_err())?;
	}
	let wrong = ids.program(
		&[3, 4],
		vec![
			ids.allocate(0, ids.register(1, 3)),
			ids.allocate(1, reg(2)),
			ids.op(
				K::Gate {
					gate: GateKind::Cx,
					arguments: vec![],
					modifiers: vec![],
				},
				&[1, 2],
				vec![ids.register(3, 3), reg(4)],
			),
		],
		&[3, 4, 0],
	);
	verify_true!(wrong.verify(CompileLimits::default()).is_err())
}

#[gtest]
fn every_use_of_a_payload_has_the_same_wire_count() -> Result<()> {
	let ids = Ids(ProgramId::fresh()?);
	let q = |i| ids.def(i, LinearType::Qubit);
	let candidate = ids.program(
		&[1, 1],
		vec![
			ids.allocate(0, q(1)),
			ids.allocate(1, q(2)),
			ids.op(K::Payload { capture: 9 }, &[1], vec![q(3)]),
			ids.op(K::Payload { capture: 9 }, &[3, 2], vec![q(4), q(5)]),
		],
		&[4, 5, 0],
	);
	verify_true!(candidate.verify(CompileLimits::default()).is_err())
}

#[gtest]
fn loop_edges_transport_each_whole_register_even_when_only_a_global_phase_runs() -> Result<()> {
	use crate::{
		GateKind,
		ssa::{BlockId, Edge},
	};
	let ids = Ids(ProgramId::fresh()?);
	let mut candidate = ids.program(
		&[3, 3],
		vec![
			ids.allocate(0, ids.register(1, 3)),
			ids.allocate(1, ids.register(2, 3)),
			ids.constant(1, ScalarValue::parse_number("1.5")?),
			ids.constant(2, ScalarValue::boolean(false)),
		],
		&[1, 2, 0],
	);
	let head = BlockId::new(ids.0, 1);
	let exit = BlockId::new(ids.0, 2);
	let jump = |target, memory| Edge {
		target,
		arguments: vec![ids.value(memory)],
	};
	entry(&mut candidate)?.terminator = Some(Terminator::Jump(jump(head, 0)));
	let mut body = entry(&mut candidate)?.clone();
	body.predecessors = vec![body.id, head];
	body.id = head;
	body.arguments = vec![Value {
		id: ids.value(3),
		ty: Type::Memory,
	}];
	body.linear_arguments = vec![
		ids.register(3, 3),
		ids.register(4, 3),
		ids.def(5, LinearType::Order),
	];
	body.instructions = vec![ids.op(
		K::Gate {
			gate: GateKind::GlobalPhase,
			arguments: vec![ids.value(1)],
			modifiers: vec![],
		},
		&[],
		vec![],
	)];
	body.terminator = Some(Terminator::Branch {
		condition: ids.value(2),
		then_edge: jump(head, 3),
		else_edge: jump(exit, 3),
	});
	body.linear_outputs = vec![ids.linear(3), ids.linear(4), ids.linear(5)];
	let mut done = body.clone();
	done.id = exit;
	done.predecessors = vec![head];
	done.arguments = vec![Value {
		id: ids.value(4),
		ty: Type::Memory,
	}];
	done.linear_arguments = vec![
		ids.register(6, 3),
		ids.register(7, 3),
		ids.def(8, LinearType::Order),
	];
	done.linear_outputs = vec![ids.linear(6), ids.linear(7), ids.linear(8)];
	done.terminator = Some(Terminator::End {
		memory: ids.value(4),
	});
	done.instructions.clear();
	candidate.blocks.extend([body, done]);
	candidate.clone().verify(CompileLimits::default())?;
	for case in 0..4 {
		let mut broken = candidate.clone();
		let [_, body, exit] = broken.blocks.as_mut_slice() else {
			return fail!("missing loop");
		};
		match case {
			0 => body.linear_outputs = vec![ids.linear(4), ids.linear(3), ids.linear(5)],
			1 => exit.linear_outputs = vec![ids.linear(3), ids.linear(4), ids.linear(8)],
			2 => {
				body.linear_arguments = vec![
					ids.register(3, 2),
					ids.register(4, 3),
					ids.def(5, LinearType::Order),
				];
			}
			_ => {
				let [phase] = body.instructions.as_mut_slice() else {
					return fail!("missing phase");
				};
				phase.order = Some(ids.order(5, 9));
				body.linear_outputs = vec![ids.linear(3), ids.linear(4), ids.linear(9)];
			}
		}
		verify_true!(broken.verify(CompileLimits::default()).is_err())?;
	}
	Ok(())
}
