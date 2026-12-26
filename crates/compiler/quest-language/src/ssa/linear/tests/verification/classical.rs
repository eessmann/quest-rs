use super::*;
#[gtest]
fn classical_edges_require_owned_dominating_definitions_and_current_memory() -> Result<()> {
	use crate::ssa::{BlockId, Edge};
	let ids = Ids(ProgramId::fresh()?);
	let edge = |i| Edge {
		target: BlockId::new(ids.0, i),
		arguments: vec![ids.value(0)],
	};
	let mut valid = ids.program(&[], vec![ids.constant(1, ScalarValue::boolean(true))], &[0]);
	entry(&mut valid)?.terminator = Some(Terminator::Branch {
		condition: ids.value(1),
		then_edge: edge(1),
		else_edge: edge(2),
	});
	for i in [1, 2] {
		let mut block = entry(&mut valid)?.clone();
		block.predecessors = vec![block.id];
		block.id = edge(i).target;
		block.instructions.clear();
		block.arguments = vec![Value {
			id: ids.value(i.saturating_add(1)),
			ty: Type::Memory,
		}];
		block.linear_arguments = vec![ids.def(i, LinearType::Order)];
		block.linear_outputs = vec![ids.linear(i)];
		block.terminator = Some(Terminator::End {
			memory: ids.value(i.saturating_add(1)),
		});
		valid.blocks.push(block);
	}
	let [_, left, right] = valid.blocks.as_mut_slice() else {
		return fail!("branch missing");
	};
	left.instructions
		.push(ids.constant(4, ScalarValue::boolean(false)));
	right.instructions.push(Instruction {
		results: vec![Value {
			id: ids.value(5),
			ty: Type::Scalar(ScalarType::Bool),
		}],
		..ids.op(
			K::Unary {
				operator: crate::syntax::UnaryOperator::Not,
				value: ids.value(1),
			},
			&[],
			vec![],
		)
	});
	right.terminator = Some(Terminator::End {
		memory: ids.value(3),
	});
	let [op] = right.instructions.as_mut_slice() else {
		return fail!("missing unary");
	};
	op.order = Some(crate::ssa::linear::Order {
		input: ids.linear(2),
		output: ids.linear(3),
	});
	right.linear_outputs = vec![ids.linear(3)];
	valid.clone().verify(CompileLimits::default())?;
	for case in 0..8 {
		let mut broken = valid.clone();
		let [start, left, right] = broken.blocks.as_mut_slice() else {
			return fail!("missing blocks");
		};
		let [op] = right.instructions.as_mut_slice() else {
			return fail!("missing unary");
		};
		let [result] = op.results.as_mut_slice() else {
			return fail!("missing result");
		};
		match case {
			0 => left.predecessors.clear(),
			1 => {
				left.terminator = Some(Terminator::End {
					memory: ids.value(0),
				});
			}
			2 => {
				op.kind = K::Unary {
					operator: crate::syntax::UnaryOperator::Not,
					value: ids.value(4),
				}
			}
			3 => result.id = ids.value(1),
			4 => result.ty = Type::Qubit(1),
			5 => start.sealed = false,
			6 => result.id = Ids(ProgramId::fresh()?).value(5),
			_ => {
				op.kind = K::Unary {
					operator: crate::syntax::UnaryOperator::Not,
					value: ids.value(5),
				}
			}
		}
		verify_that!(broken.verify(CompileLimits::default()), err(anything()))?;
	}
	Ok(())
}

#[gtest]
fn classical_storage_requires_initialization_and_excludes_quantum_slots() -> Result<()> {
	let ids = Ids(ProgramId::fresh()?);
	let slot = SlotId::new(ids.0, 1);
	let place = Place {
		slot,
		indices: vec![],
	};
	let boolean = Type::Scalar(ScalarType::Bool);
	let store = Instruction {
		order: Some(ids.order(0, 2)),
		results: vec![Value {
			id: ids.value(2),
			ty: Type::Memory,
		}],
		..ids.op(
			K::Store {
				place: place.clone(),
				value: ids.value(1),
				memory: ids.value(0),
				initializing: true,
			},
			&[],
			vec![],
		)
	};
	let load = Instruction {
		results: vec![Value {
			id: ids.value(3),
			ty: boolean.clone(),
		}],
		..ids.op(
			K::Load {
				place,
				memory: ids.value(2),
			},
			&[],
			vec![],
		)
	};
	let mut valid = ids.program(
		&[1],
		vec![
			ids.allocate(0, ids.def(1, LinearType::Qubit)),
			ids.constant(1, ScalarValue::boolean(true)),
			store,
			load,
		],
		&[1, 2],
	);
	valid.slots.push(Slot {
		id: slot,
		region: valid.entry,
		name: "answer".into(),
		ty: boolean,
		mutable: true,
		interface: Interface::Output,
		reference: false,
	});
	entry(&mut valid)?.terminator = Some(Terminator::End {
		memory: ids.value(2),
	});
	valid.clone().verify(CompileLimits::default())?;
	for case in 0..6 {
		let mut broken = valid.clone();
		let block = entry(&mut broken)?;
		let [_, _, store, load] = block.instructions.as_mut_slice() else {
			return fail!("missing instructions");
		};
		let (
			K::Store { place, .. },
			K::Load {
				place: source,
				memory,
			},
		) = (&mut store.kind, &mut load.kind)
		else {
			return fail!("missing access");
		};
		match case {
			0 => source.slot = SlotId::new(ids.0, 0),
			1 => place.slot = SlotId::new(ids.0, 0),
			2 => *memory = ids.value(0),
			3 => place.slot = SlotId::new(ProgramId::fresh()?, 1),
			4 => source.indices.push(ids.value(1)),
			_ => {
				*memory = ids.value(0);
				block.linear_outputs = vec![ids.linear(1), ids.linear(0)];
				block.terminator = Some(Terminator::End { memory: *memory });
				block
					.instructions
					.retain(|item| !matches!(item.kind, K::Store { .. }));
			}
		}
		verify_true!(broken.verify(CompileLimits::default()).is_err())?;
	}
	Ok(())
}

#[gtest]
fn order_preserves_sampling_relative_to_classical_failures() -> Result<()> {
	use crate::{classical::Width, syntax::BinaryOperator};
	let ids = Ids(ProgramId::fresh()?);
	let one = ScalarValue::parse_number("1")?;
	let zero = ScalarValue::parse_number("0")?;
	let q = |i| ids.def(i, LinearType::Qubit);
	let mut valid = ids.program(
		&[1],
		vec![
			ids.allocate(0, q(1)),
			ids.constant(1, one),
			ids.constant(2, zero),
			Instruction {
				order: Some(ids.order(0, 3)),
				results: vec![Value {
					id: ids.value(3),
					ty: Type::Scalar(ScalarType::Bit(Width::new(1)?)),
				}],
				..ids.op(K::Measure, &[1], vec![q(2)])
			},
			Instruction {
				order: Some(ids.order(3, 4)),
				results: vec![Value {
					id: ids.value(4),
					ty: Type::Scalar(one.ty()),
				}],
				..ids.op(
					K::Binary {
						operator: BinaryOperator::Divide,
						left: ids.value(1),
						right: ids.value(2),
					},
					&[],
					vec![],
				)
			},
			Instruction {
				order: Some(ids.order(4, 6)),
				..ids.op(K::Reset, &[2], vec![q(5)])
			},
			// Even an unindexed whole write can fail on uninitialized storage.
			Instruction {
				order: Some(ids.order(6, 7)),
				results: vec![Value {
					id: ids.value(5),
					ty: Type::Memory,
				}],
				..ids.op(
					K::Store {
						place: Place {
							slot: SlotId::new(ids.0, 1),
							indices: vec![],
						},
						value: ids.value(1),
						memory: ids.value(0),
						initializing: false,
					},
					&[],
					vec![],
				)
			},
		],
		&[5, 7],
	);
	valid.slots.push(Slot {
		id: SlotId::new(ids.0, 1),
		region: valid.entry,
		name: "output".into(),
		ty: Type::Scalar(one.ty()),
		mutable: true,
		interface: Interface::Output,
		reference: false,
	});
	entry(&mut valid)?.terminator = Some(Terminator::End {
		memory: ids.value(5),
	});
	valid.clone().verify(CompileLimits::default())?;
	for case in 0..6 {
		let mut broken = valid.clone();
		let block = entry(&mut broken)?;
		let [_, _, _, measure, division, reset, store] = block.instructions.as_mut_slice() else {
			return fail!("missing effect");
		};
		match case {
			0 => {
				division.order = None;
				reset.order = Some(ids.order(3, 6));
			}
			1 => {
				measure.order = None;
				division.order = Some(ids.order(0, 4));
			}
			2 => {
				reset.order = None;
				store.order = Some(ids.order(4, 7));
			}
			3 => reset.order = Some(ids.order(3, 6)),
			4 => {
				store.order = None;
				block.linear_outputs = vec![ids.linear(5), ids.linear(6)];
			}
			_ => block.linear_outputs = vec![ids.linear(5), ids.linear(0)],
		}
		verify_true!(broken.verify(CompileLimits::default()).is_err())?;
	}
	Ok(())
}

#[gtest]
fn array_results_cannot_exceed_storage_by_reusing_an_operand() -> Result<()> {
	let ids = Ids(ProgramId::fresh()?);
	let scalar = ScalarValue::parse_number("1")?;
	let mut instructions = vec![ids.constant(1, scalar)];
	let mut previous = ids.value(1);
	for rank in 1..=32usize {
		let result = ids.value(rank.saturating_add(1));
		instructions.push(Instruction {
			results: vec![Value {
				id: result,
				ty: Type::Array {
					element: scalar.ty(),
					dimensions: vec![2; rank],
				},
			}],
			..ids.op(
				K::Array {
					values: vec![previous; 2],
				},
				&[],
				vec![],
			)
		});
		previous = result;
	}
	let candidate = ids.program(&[], instructions, &[0]);
	let Err(error) = candidate.verify(CompileLimits::default()) else {
		return fail!("accepted an oversized array result");
	};
	verify_eq!(error.kind, crate::semantic::ErrorKind::Resource)
}

#[gtest]
fn a_range_successor_requires_signed_or_unsigned_storage() -> Result<()> {
	let ids = Ids(ProgramId::fresh()?);
	let candidate = |scalar: ScalarValue| {
		ids.program(
			&[],
			vec![
				ids.constant(1, scalar),
				Instruction {
					order: Some(ids.order(0, 1)),
					results: vec![
						Value {
							id: ids.value(2),
							ty: Type::Scalar(scalar.ty()),
						},
						Value {
							id: ids.value(3),
							ty: Type::Scalar(ScalarType::Bool),
						},
					],
					..ids.op(
						K::RangeAdvance {
							current: ids.value(1),
							step: ids.value(1),
							end: ids.value(1),
						},
						&[],
						vec![],
					)
				},
			],
			&[1],
		)
	};
	candidate(ScalarValue::parse_number("1")?).verify(CompileLimits::default())?;
	verify_true!(
		candidate(ScalarValue::bitstring("1")?)
			.verify(CompileLimits::default())
			.is_err()
	)
}
