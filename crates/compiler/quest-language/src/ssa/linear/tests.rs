//! Hand-built candidates exercise the same interfaces as program consumers.
use super::{Block, Instruction, InstructionKind as K, LinearId, LinearType, LinearValue, Program};
use crate::{
	GateKind,
	ssa::{
		BlockId, Interface, ProgramId, Region, RegionId, Slot, SlotId, Terminator, Type, Value,
		ValueId,
	},
};
use googletest::prelude::*;

#[derive(Clone, Copy)]
struct Ids(ProgramId);

impl Ids {
	fn linear(self, index: usize) -> LinearId {
		LinearId::new(self.0, index)
	}

	fn def(self, index: usize, ty: LinearType) -> LinearValue {
		LinearValue {
			id: self.linear(index),
			ty,
		}
	}

	fn register(self, index: usize, width: usize) -> LinearValue {
		self.def(index, LinearType::Register { width, out: vec![] })
	}

	fn allocate(self, slot: usize, result: LinearValue) -> Instruction {
		self.op(
			K::Allocate {
				slot: SlotId::new(self.0, slot),
			},
			&[],
			vec![result],
		)
	}

	fn value(self, index: usize) -> ValueId {
		ValueId::new(self.0, index)
	}

	fn op(self, kind: K, inputs: &[usize], outputs: Vec<LinearValue>) -> Instruction {
		Instruction {
			kind,
			results: vec![],
			linear_operands: inputs.iter().map(|i| self.linear(*i)).collect(),
			linear_results: outputs,
			order: None,
			span: None,
		}
	}

	fn program(
		self,
		widths: &[usize],
		instructions: Vec<Instruction>,
		outputs: &[usize],
	) -> Program {
		let entry = RegionId::new(self.0, 0);
		let block = BlockId::new(self.0, 0);
		let memory = self.value(0);
		Program {
			id: self.0,
			entry,
			regions: vec![Region {
				id: entry,
				name: "main".into(),
				entry: block,
				parameters: vec![],
				result: Type::Void,
				gate: false,
				oracle: None,
				terminal_fused: false,
			}],
			slots: widths
				.iter()
				.enumerate()
				.map(|(i, &width)| Slot {
					id: SlotId::new(self.0, i),
					region: entry,
					name: format!("q{i}"),
					ty: Type::Qubit(width),
					mutable: true,
					interface: Interface::Local,
					reference: false,
				})
				.collect(),
			blocks: vec![Block {
				id: block,
				region: entry,
				arguments: vec![Value {
					id: memory,
					ty: Type::Memory,
				}],
				linear_arguments: vec![self.def(0, LinearType::Order)],
				instructions,
				terminator: Some(Terminator::End { memory }),
				linear_outputs: outputs.iter().map(|i| self.linear(*i)).collect(),
				predecessors: vec![],
				sealed: true,
			}],
		}
	}
}

#[gtest]
fn independent_gates_feed_both_operands_of_a_two_result_gate() -> Result<()> {
	let ids = Ids(ProgramId::fresh()?);
	let q = |i| ids.def(i, LinearType::Qubit);
	let register = |i, out| {
		ids.def(
			i,
			LinearType::Register {
				width: 1_000_000,
				out,
			},
		)
	};
	let gate = |gate| K::Gate {
		gate,
		arguments: vec![],
		modifiers: vec![],
	};
	let program = ids.program(
		&[1_000_000],
		vec![
			ids.allocate(0, register(1, vec![])),
			ids.op(
				K::Take {
					indices: vec![3, 999_999],
				},
				&[1],
				vec![register(2, vec![3, 999_999]), q(3), q(4)],
			),
			ids.op(gate(GateKind::H), &[3], vec![q(5)]),
			ids.op(gate(GateKind::X), &[4], vec![q(6)]),
			ids.op(gate(GateKind::Cx), &[5, 6], vec![q(7), q(8)]),
			ids.op(K::Put, &[2, 7, 8], vec![register(9, vec![])]),
		],
		&[9, 0],
	);

	#[cfg(feature = "serde")]
	let program = {
		let bytes = serde_json::to_vec(&program)?;
		verify_that!(bytes.len(), lt(8192))?;
		let restored: Program = serde_json::from_slice(&bytes)?;
		verify_eq!(restored, program)?;
		restored
	};

	program
		.clone()
		.verify(crate::semantic::CompileLimits::default())?;
	let [block] = program.blocks.as_slice() else {
		return fail!("missing entry");
	};
	let [_, _, h, x, cx, put] = block.instructions.as_slice() else {
		return fail!("missing gate");
	};
	verify_eq!(h.linear_uses().collect::<Vec<_>>(), vec![ids.linear(3)])?;
	verify_eq!(x.linear_uses().collect::<Vec<_>>(), vec![ids.linear(4)])?;
	verify_eq!(
		cx.linear_uses().collect::<Vec<_>>(),
		vec![ids.linear(5), ids.linear(6)]
	)?;
	verify_eq!(
		cx.linear_definitions().collect::<Vec<_>>(),
		vec![ids.linear(7), ids.linear(8)]
	)?;
	verify_eq!(
		put.linear_uses().collect::<Vec<_>>(),
		[2, 7, 8].map(|i| ids.linear(i)).to_vec()
	)
}

#[gtest]
fn checked_take_keeps_index_order_across_registers_and_put_never_rechecks() -> Result<()> {
	use super::{Check, Order};
	use crate::classical::ScalarValue;
	let ids = Ids(ProgramId::fresh()?);
	let q = |i| ids.def(i, LinearType::Qubit);
	let register = |i| ids.register(i, 4);
	let held = |i, count| ids.def(i, LinearType::Held { width: 4, count });
	let constant = |i, text| -> Result<Instruction> {
		let value = ScalarValue::parse_number(text)?;
		Ok(Instruction {
			results: vec![Value {
				id: ids.value(i),
				ty: Type::Scalar(value.ty()),
			}],
			..ids.op(K::Constant(value), &[], vec![])
		})
	};
	let selection = |register, indices: &[usize]| Check::Selection {
		register,
		indices: indices.iter().map(|i| ids.value(*i)).collect(),
	};
	let take = Instruction {
		order: Some(Order {
			input: ids.linear(0),
			output: ids.linear(8),
		}),
		..ids.op(
			K::CheckedTake {
				checks: vec![
					Check::Power(ids.value(3)),
					selection(0, &[2, 1]),
					selection(1, &[1]),
					selection(0, &[3]),
				],
			},
			&[1, 2],
			vec![held(3, 2), held(4, 1), q(5), q(6), q(7)],
		)
	};
	let gate = K::Gate {
		gate: GateKind::Cx,
		arguments: vec![],
		modifiers: vec![
			crate::ssa::GateModifier::Power(ids.value(3)),
			crate::ssa::GateModifier::Control {
				positive: false,
				count: 1,
			},
		],
	};
	let program = ids.program(
		&[4, 4],
		vec![
			ids.allocate(0, register(1)),
			ids.allocate(1, register(2)),
			constant(1, "0")?,
			constant(2, "2")?,
			constant(3, "1")?,
			take,
			ids.op(gate, &[5, 6, 7], vec![q(9), q(10), q(11)]),
			ids.op(
				K::PutHeld,
				&[3, 4, 9, 10, 11],
				vec![register(12), register(13)],
			),
		],
		&[12, 13, 8],
	);
	#[cfg(feature = "serde")]
	let program = serde_json::from_slice::<Program>(&serde_json::to_vec(&program)?)?;
	program
		.clone()
		.verify(crate::semantic::CompileLimits::default())?;
	let [block] = program.blocks.as_slice() else {
		return fail!("missing entry");
	};
	let [.., take, gate, put] = block.instructions.as_slice() else {
		return fail!("missing checked group");
	};
	verify_eq!(
		take.kind.operands(),
		[3, 2, 1, 1, 3].map(|i| ids.value(i)).to_vec()
	)?;
	verify_eq!(
		take.linear_uses().collect::<Vec<_>>(),
		[1, 2, 0].map(|i| ids.linear(i)).to_vec()
	)?;
	verify_eq!(
		take.linear_definitions().collect::<Vec<_>>(),
		[3, 4, 5, 6, 7, 8].map(|i| ids.linear(i)).to_vec()
	)?;
	verify_eq!(gate.kind.operands(), vec![ids.value(3)])?;
	verify_true!(put.kind.operands().is_empty())?;
	verify_eq!(
		put.linear_uses().collect::<Vec<_>>(),
		[3, 4, 9, 10, 11].map(|i| ids.linear(i)).to_vec()
	)
}

#[gtest]
fn either_branch_forwards_the_same_whole_register_and_order_token() -> Result<()> {
	use crate::{
		classical::{ScalarType, ScalarValue},
		ssa::Edge,
	};
	let ids = Ids(ProgramId::fresh()?);
	let register = |i| ids.register(i, 8);
	let mut program = ids.program(
		&[8],
		vec![
			ids.allocate(0, register(1)),
			Instruction {
				results: vec![Value {
					id: ids.value(1),
					ty: Type::Scalar(ScalarType::Bool),
				}],
				..ids.op(K::Constant(ScalarValue::boolean(true)), &[], vec![])
			},
		],
		&[1, 0],
	);
	let [entry] = program.blocks.as_mut_slice() else {
		return fail!("missing entry");
	};
	let edge = |i| Edge {
		target: BlockId::new(ids.0, i),
		arguments: vec![ids.value(0)],
	};
	entry.terminator = Some(Terminator::Branch {
		condition: ids.value(1),
		then_edge: edge(1),
		else_edge: edge(2),
	});
	let predecessor = entry.id;
	for (block, q, order, memory) in [(1, 2, 3, 2), (2, 4, 5, 3)] {
		let memory = ids.value(memory);
		program.blocks.push(Block {
			id: BlockId::new(ids.0, block),
			region: program.entry,
			arguments: vec![Value {
				id: memory,
				ty: Type::Memory,
			}],
			linear_arguments: vec![register(q), ids.def(order, LinearType::Order)],
			instructions: vec![],
			terminator: Some(Terminator::End { memory }),
			linear_outputs: vec![ids.linear(q), ids.linear(order)],
			predecessors: vec![predecessor],
			sealed: true,
		});
	}
	#[cfg(feature = "serde")]
	let program = serde_json::from_slice::<Program>(&serde_json::to_vec(&program)?)?;
	program
		.clone()
		.verify(crate::semantic::CompileLimits::default())?;
	let [entry, yes, no] = program.blocks.as_slice() else {
		return fail!("missing branch");
	};
	let outgoing = entry
		.successors()
		.map(|(edge, args)| (edge.target, args))
		.collect::<Vec<_>>();
	let expected = [ids.linear(1), ids.linear(0)];
	verify_eq!(
		outgoing,
		vec![(yes.id, expected.as_slice()), (no.id, expected.as_slice())]
	)?;
	verify_eq!(yes.successors().count(), 0)?;
	verify_eq!(no.linear_outputs, vec![ids.linear(4), ids.linear(5)])
}

#[gtest]
fn calls_keep_signature_order_before_controls_and_classical_indices_in_bounds_order() -> Result<()>
{
	use super::{CallArgument, Check};
	use crate::ssa::{Access, AccessMode, GateModifier, Place};
	let ids = Ids(ProgramId::fresh()?);
	let actual = Place {
		slot: SlotId::new(ids.0, 0),
		indices: vec![ids.value(4)],
	};
	let take = K::CheckedTake {
		checks: vec![
			Check::Selection {
				register: 0,
				indices: vec![ids.value(3)],
			},
			Check::Reference(actual.clone()),
			Check::Selection {
				register: 1,
				indices: vec![ids.value(5)],
			},
		],
	};
	let mixed = K::Call {
		region: RegionId::new(ids.0, 1),
		arguments: vec![
			CallArgument::Value(ids.value(1)),
			CallArgument::Quantum,
			CallArgument::Reference {
				place: actual.clone(),
				mutable: true,
			},
			CallArgument::Quantum,
		],
		modifiers: vec![],
		memory: Some(ids.value(0)),
	};
	verify_eq!(
		take.operands(),
		vec![ids.value(3), ids.value(4), ids.value(5)]
	)?;
	verify_eq!(mixed.memory(), Some(ids.value(0)))?;
	verify_eq!(
		mixed.operands(),
		vec![ids.value(0), ids.value(1), ids.value(4)]
	)?;
	verify_eq!(
		mixed.accesses(),
		vec![Access {
			place: actual,
			mode: AccessMode::Write
		}]
	)?;
	let coherent = ids.op(
		K::Call {
			region: RegionId::new(ids.0, 2),
			arguments: vec![
				CallArgument::Value(ids.value(1)),
				CallArgument::Quantum,
				CallArgument::Quantum,
			],
			modifiers: vec![
				GateModifier::Control {
					positive: false,
					count: 1,
				},
				GateModifier::Power(ids.value(2)),
			],
			memory: None,
		},
		&[2, 1, 0],
		(3..6).map(|i| ids.def(i, LinearType::Qubit)).collect(),
	);
	verify_eq!(coherent.kind.operands(), vec![ids.value(1), ids.value(2)])?;
	verify_eq!(
		coherent.call_operands(),
		Some((
			[ids.linear(2), ids.linear(1)].as_slice(),
			[ids.linear(0)].as_slice()
		))
	)?;
	verify_eq!(
		coherent.linear_definitions().collect::<Vec<_>>(),
		[3, 4, 5].map(|i| ids.linear(i)).to_vec()
	)
}

#[gtest]
fn classical_uses_include_memory_indices_and_every_expression_input() -> Result<()> {
	use crate::{
		classical::ScalarType,
		ssa::{AccessMode, Effect, Place},
		syntax::{BinaryOperator, UnaryOperator},
	};
	let ids = Ids(ProgramId::fresh()?);
	let [memory, a, b, c] = [0, 1, 2, 3].map(|index| ids.value(index));
	let slot = SlotId::new(ids.0, 0);
	let place = Place {
		slot,
		indices: vec![b, c],
	};
	let ty = ScalarType::Bool;
	for (kind, inputs) in [
		(
			K::Unary {
				operator: UnaryOperator::Negate,
				value: a,
			},
			vec![a],
		),
		(
			K::Binary {
				operator: BinaryOperator::Add,
				left: b,
				right: a,
			},
			vec![b, a],
		),
		(K::Cast { value: b, ty }, vec![b]),
		(K::GateParameter { value: c }, vec![c]),
		(
			K::Array {
				values: vec![b, a, b],
			},
			vec![b, a, b],
		),
		(
			K::Builtin {
				name: "cos".into(),
				arguments: vec![c],
			},
			vec![c],
		),
		(K::Index { value: c, index: b }, vec![c, b]),
		(
			K::Capture {
				index: 0,
				ty: Type::Scalar(ty),
			},
			vec![],
		),
		(
			K::RangeAdvance {
				current: a,
				step: b,
				end: c,
			},
			vec![a, b, c],
		),
	] {
		verify_eq!(kind.operands(), inputs)?;
		verify_eq!(kind.effect(), Effect::Pure)?;
	}
	let load = K::Load {
		place: place.clone(),
		memory,
	};
	let store = K::Store {
		place,
		value: a,
		memory,
		initializing: false,
	};
	verify_eq!(load.operands(), vec![memory, b, c])?;
	verify_eq!(store.operands(), vec![memory, a, b, c])?;
	verify_eq!(
		load.accesses().first().map(|access| access.mode),
		Some(AccessMode::Read)
	)?;
	verify_eq!(
		store.accesses().first().map(|access| access.mode),
		Some(AccessMode::Write)
	)?;
	for kind in [K::Input { slot, memory }, K::AllocateArray { slot, memory }] {
		verify_eq!(kind.operands(), vec![memory])?;
		verify_eq!(
			kind.accesses().first().map(|access| access.place.slot),
			Some(slot)
		)?;
	}
	let assertion = K::Assert {
		condition: a,
		message: "bad input".into(),
		memory,
	};
	verify_eq!(assertion.operands(), vec![memory, a])
}

#[gtest]
fn quantum_dependencies_leave_classical_memory_untouched() -> Result<()> {
	use super::Order;
	use crate::classical::{ScalarType, Width};
	let ids = Ids(ProgramId::fresh()?);
	let q = |i| ids.def(i, LinearType::Qubit);
	let register = |i| ids.register(i, 8);
	let phase = ids.op(
		K::Gate {
			gate: GateKind::GlobalPhase,
			arguments: vec![ids.value(1)],
			modifiers: vec![],
		},
		&[],
		vec![],
	);
	let broadcast = ids.op(
		K::Gate {
			gate: GateKind::Cx,
			arguments: vec![],
			modifiers: vec![],
		},
		&[0, 1],
		vec![q(3), register(4)],
	);
	let payload = ids.op(K::Payload { capture: 7 }, &[3], vec![q(5)]);
	let barrier = ids.op(K::Barrier { all: true }, &[5, 4], vec![q(6), register(7)]);
	let measure = Instruction {
		results: vec![Value {
			id: ids.value(2),
			ty: Type::Scalar(ScalarType::Bit(Width::new(8)?)),
		}],
		order: Some(Order {
			input: ids.linear(2),
			output: ids.linear(9),
		}),
		..ids.op(K::Measure, &[7], vec![register(8)])
	};
	let reset = Instruction {
		order: Some(Order {
			input: ids.linear(9),
			output: ids.linear(11),
		}),
		..ids.op(K::Reset, &[6], vec![q(10)])
	};
	for item in [&phase, &broadcast, &payload, &barrier, &measure, &reset] {
		verify_eq!(item.kind.memory(), None)?;
		verify_true!(item.kind.accesses().is_empty())?;
	}
	verify_eq!(phase.kind.operands(), vec![ids.value(1)])?;
	verify_eq!(phase.linear_definitions().count(), 0)?;
	verify_eq!(
		measure.linear_definitions().collect::<Vec<_>>(),
		vec![ids.linear(8), ids.linear(9)]
	)?;
	verify_eq!(
		reset.linear_uses().collect::<Vec<_>>(),
		vec![ids.linear(6), ids.linear(9)]
	)
}

mod edit;
mod verification;
