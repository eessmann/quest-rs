use super::*;
use crate::ssa::{BlockId, GateModifier, OracleId, Region, RegionId};

impl Ids {
	fn declare(self, program: &mut Program, parameters: &[Type], gate: bool) -> RegionId {
		// Keep classical and linear IDs sparse to allow later call-site edits.
		let number = program.regions.len();
		let base = number.saturating_mul(100);
		let region = RegionId::new(self.0, number);
		let block = BlockId::new(self.0, program.blocks.len());
		let mut slots = vec![];
		let mut linear = vec![];
		for ty in parameters {
			let id = SlotId::new(self.0, program.slots.len());
			program.slots.push(Slot {
				id,
				region,
				name: format!("p{}", id.index()),
				ty: ty.clone(),
				mutable: true,
				interface: Interface::Parameter,
				reference: true,
			});
			slots.push(id);
			if let Type::Qubit(width) = ty {
				let index = base.saturating_add(linear.len());
				linear.push(if *width == 1 {
					self.def(index, LinearType::Qubit)
				} else {
					self.register(index, *width)
				});
			}
		}
		linear.push(self.def(base.saturating_add(linear.len()), LinearType::Order));
		let memory = self.value(base);
		program.regions.push(Region {
			id: region,
			name: format!("f{number}"),
			entry: block,
			parameters: slots,
			result: Type::Void,
			gate,
			oracle: None,
			terminal_fused: false,
		});
		program.blocks.push(crate::ssa::linear::Block {
			id: block,
			region,
			arguments: vec![Value {
				id: memory,
				ty: Type::Memory,
			}],
			linear_outputs: linear.iter().map(|arg| arg.id).collect(),
			linear_arguments: linear,
			instructions: vec![],
			terminator: Some(Terminator::Return {
				value: None,
				memory,
			}),
			predecessors: vec![],
			sealed: true,
		});
		region
	}
}

#[gtest]
fn checked_calls_validate_signature_classical_memory_and_reference_check_position() -> Result<()> {
	let ids = Ids(ProgramId::fresh()?);
	let q = |i| ids.def(i, LinearType::Qubit);
	let index = ScalarValue::parse_number("1")?;
	let buffer = SlotId::new(ids.0, 1);
	let place = Place {
		slot: buffer,
		indices: vec![ids.value(1)],
	};
	let mut valid = ids.program(
		&[2],
		vec![ids.allocate(0, ids.register(1, 2)), ids.constant(1, index)],
		&[7, 6],
	);
	valid.slots.push(Slot {
		id: buffer,
		region: valid.entry,
		name: "array".into(),
		ty: Type::Array {
			element: index.ty(),
			dimensions: vec![2, 2],
		},
		interface: Interface::Local,
		mutable: true,
		reference: false,
	});
	let callee = ids.declare(
		&mut valid,
		&[
			Type::Qubit(1),
			Type::Array {
				element: index.ty(),
				dimensions: vec![2],
			},
		],
		false,
	);
	let block = entry(&mut valid)?;
	block.instructions.extend([
		Instruction {
			results: vec![Value {
				id: ids.value(2),
				ty: Type::Array {
					element: index.ty(),
					dimensions: vec![2],
				},
			}],
			..ids.op(
				K::Array {
					values: vec![ids.value(1); 2],
				},
				&[],
				vec![],
			)
		},
		Instruction {
			results: vec![Value {
				id: ids.value(3),
				ty: Type::Array {
					element: index.ty(),
					dimensions: vec![2, 2],
				},
			}],
			..ids.op(
				K::Array {
					values: vec![ids.value(2); 2],
				},
				&[],
				vec![],
			)
		},
		Instruction {
			results: vec![Value {
				id: ids.value(4),
				ty: Type::Memory,
			}],
			order: Some(ids.order(0, 8)),
			..ids.op(
				K::Store {
					place: Place {
						slot: buffer,
						indices: vec![],
					},
					value: ids.value(3),
					memory: ids.value(0),
					initializing: true,
				},
				&[],
				vec![],
			)
		},
		Instruction {
			order: Some(ids.order(8, 4)),
			..ids.op(
				K::CheckedTake {
					checks: vec![
						Check::Selection {
							register: 0,
							indices: vec![ids.value(1)],
						},
						Check::Reference(place.clone()),
					],
				},
				&[1],
				vec![ids.def(2, LinearType::Held { width: 2, count: 1 }), q(3)],
			)
		},
		Instruction {
			order: Some(ids.order(4, 6)),
			results: vec![Value {
				id: ids.value(5),
				ty: Type::Memory,
			}],
			..ids.op(
				K::Call {
					region: callee,
					arguments: vec![
						CallArgument::Quantum,
						CallArgument::Reference {
							place,
							mutable: true,
						},
					],
					modifiers: vec![],
					memory: Some(ids.value(4)),
				},
				&[3],
				vec![q(5)],
			)
		},
		ids.op(K::PutHeld, &[2, 5], vec![ids.register(7, 2)]),
	]);
	block.terminator = Some(Terminator::End {
		memory: ids.value(5),
	});
	valid.clone().verify(CompileLimits::default())?;
	for case in 0..8 {
		let mut broken = valid.clone();
		let block = entry(&mut broken)?;
		let [.., take, call, _] = block.instructions.as_mut_slice() else {
			return fail!("missing group");
		};
		let K::Call {
			region,
			arguments,
			modifiers,
			memory,
		} = &mut call.kind
		else {
			return fail!("missing call");
		};
		let K::CheckedTake { checks } = &mut take.kind else {
			return fail!("missing take");
		};
		match case {
			0 => checks.reverse(),
			1 => arguments.reverse(),
			2 => *memory = None,
			3 => modifiers.push(GateModifier::Adjoint),
			4 => *region = RegionId::new(ProgramId::fresh()?, 1),
			5 => {
				call.order = None;
				block.linear_outputs = vec![ids.linear(7), ids.linear(4)];
			}
			6 => {
				let [_, CallArgument::Reference { mutable, .. }] = arguments.as_mut_slice() else {
					return fail!("missing argument");
				};
				*mutable = false;
			}
			_ => {
				let [_, CallArgument::Reference { place, .. }] = arguments.as_mut_slice() else {
					return fail!("missing reference");
				};
				place.slot = SlotId::new(ids.0, 0);
				checks.pop();
				checks.push(Check::Reference(place.clone()));
			}
		}
		verify_true!(broken.verify(CompileLimits::default()).is_err())?;
	}
	Ok(())
}

#[gtest]
fn order_flows_through_calls_and_backend_requirements_follow_only_reachable_code() -> Result<()> {
	let ids = Ids(ProgramId::fresh()?);
	let q = |i| ids.def(i, LinearType::Qubit);
	let mut valid = ids.program(&[1], vec![ids.allocate(0, q(1))], &[2, 3]);
	let params = [Type::Qubit(1)];
	let middle = ids.declare(&mut valid, &params, false);
	let leaf = ids.declare(&mut valid, &params, false);
	let unused = ids.declare(&mut valid, &params, false);
	let call = |region, input, output, before, after| Instruction {
		order: Some(ids.order(before, after)),
		..ids.op(
			K::Call {
				region,
				arguments: vec![CallArgument::Quantum],
				modifiers: vec![],
				memory: None,
			},
			&[input],
			vec![q(output)],
		)
	};
	let [main, mid, body, dead] = valid.blocks.as_mut_slice() else {
		return fail!("missing declarations");
	};
	main.instructions.push(call(middle, 1, 2, 0, 3));
	mid.instructions.push(call(leaf, 100, 102, 101, 103));
	mid.linear_outputs = vec![ids.linear(102), ids.linear(103)];
	body.instructions
		.push(ids.op(K::Payload { capture: 42 }, &[200], vec![q(202)]));
	body.instructions.push(Instruction {
		order: Some(ids.order(201, 204)),
		..ids.op(K::Reset, &[202], vec![q(203)])
	});
	body.linear_outputs = vec![ids.linear(203), ids.linear(204)];
	dead.instructions
		.push(ids.op(K::Payload { capture: 55 }, &[300], vec![q(302)]));
	dead.linear_outputs = vec![ids.linear(302), ids.linear(301)];
	let limits = CompileLimits {
		call_depth: 3,
		..CompileLimits::default()
	};
	let checked = valid.clone().verify(limits)?;
	verify_true!(checked.reachable_reset())?;
	verify_true!(checked.requirements().payload())?;
	verify_false!(checked.requirements().oracle())?;
	verify_eq!(
		checked.reachable_payloads(),
		&std::collections::BTreeSet::from([42])
	)?;
	verify_true!(
		valid
			.clone()
			.verify(CompileLimits {
				call_depth: 2,
				..limits
			})
			.is_err()
	)?;
	for case in 0..5 {
		let mut broken = valid.clone();
		let [main, mid, _, dead] = broken.blocks.as_mut_slice() else {
			return fail!("missing declarations");
		};
		let [_, outer] = main.instructions.as_mut_slice() else {
			return fail!("missing outer call");
		};
		let [inner] = mid.instructions.as_mut_slice() else {
			return fail!("missing inner call");
		};
		match case {
			0 => {
				outer.order = None;
				main.linear_outputs = vec![ids.linear(2), ids.linear(0)];
			}
			1 => {
				inner.order = None;
				mid.linear_outputs = vec![ids.linear(102), ids.linear(101)];
			}
			2 => {
				dead.instructions = vec![call(unused, 300, 302, 301, 303)];
				dead.linear_outputs = vec![ids.linear(302), ids.linear(303)];
			}
			3 => {
				inner.linear_operands = vec![ids.linear(1)];
			}
			_ => {
				dead.linear_outputs = vec![ids.linear(300), ids.linear(301)];
			}
		}
		verify_true!(broken.verify(limits).is_err())?;
	}
	Ok(())
}

#[gtest]
fn inverse_and_power_calls_order_nested_oracle_failures_but_adjoint_is_total() -> Result<()> {
	let ids = Ids(ProgramId::fresh()?);
	let q = |i| ids.def(i, LinearType::Qubit);
	let mut candidate = ids.program(
		&[1, 3],
		vec![
			ids.allocate(0, q(1)),
			ids.allocate(1, ids.register(2, 3)),
			ids.constant(1, ScalarValue::parse_number("-1")?),
		],
		&[3, 4, 5],
	);
	let gate = ids.declare(&mut candidate, &[Type::Qubit(1)], true);
	let oracle = ids.declare(&mut candidate, &[Type::Qubit(1)], true);
	let [_, _, region] = candidate.regions.as_mut_slice() else {
		return fail!("missing oracle");
	};
	region.oracle = Some(OracleId::new(33));
	let [main, wrapper, _] = candidate.blocks.as_mut_slice() else {
		return fail!("missing gate");
	};
	let call = |region, modifiers| K::Call {
		region,
		arguments: vec![CallArgument::Quantum],
		modifiers,
		memory: None,
	};
	wrapper
		.instructions
		.push(ids.op(call(oracle, vec![]), &[100], vec![q(102)]));
	wrapper.linear_outputs = vec![ids.linear(102), ids.linear(101)];
	let control = GateModifier::Control {
		positive: false,
		count: 1,
	};
	main.instructions.push(Instruction {
		order: Some(ids.order(0, 5)),
		..ids.op(
			call(gate, vec![GateModifier::Inverse, control.clone()]),
			&[1, 2],
			vec![q(3), ids.register(4, 3)],
		)
	});
	let limits = CompileLimits::default();
	let checked = candidate.clone().verify(limits)?;
	verify_true!(checked.requirements().oracle())?;
	verify_eq!(
		checked.reachable_oracles(),
		&std::collections::BTreeSet::from([33])
	)?;
	for modifier in [
		GateModifier::Inverse,
		GateModifier::Power(ids.value(1)),
		GateModifier::Adjoint,
	] {
		let mut unordered = candidate.clone();
		let block = entry(&mut unordered)?;
		let Some(site) = block.instructions.last_mut() else {
			return fail!("missing call");
		};
		site.kind = call(gate, vec![modifier.clone(), control.clone()]);
		site.order = None;
		block.linear_outputs = vec![ids.linear(3), ids.linear(4), ids.linear(0)];
		verify_eq!(
			unordered.verify(limits).is_ok(),
			modifier == GateModifier::Adjoint
		)?;
	}
	let Some(region) = candidate.regions.last_mut() else {
		return fail!("missing oracle");
	};
	region.terminal_fused = true;
	verify_true!(candidate.clone().verify(limits).is_err())?;
	candidate.clone().verify_target(limits)?;
	let Some(block) = candidate.blocks.last_mut() else {
		return fail!("missing oracle block");
	};
	block
		.instructions
		.push(ids.constant(999, ScalarValue::boolean(false)));
	verify_true!(candidate.verify_target(limits).is_err())
}

#[gtest]
fn a_checked_selection_may_enter_its_call_but_never_cross_another_call() -> Result<()> {
	let ids = Ids(ProgramId::fresh()?);
	let mut program = ids.program(
		&[3],
		vec![
			ids.allocate(0, ids.register(1, 3)),
			ids.constant(1, ScalarValue::parse_number("2")?),
		],
		&[6, 4],
	);
	let callee = ids.declare(&mut program, &[Type::Qubit(1)], false);
	let unrelated = ids.declare(&mut program, &[], false);
	let call = |region, arguments| K::Call {
		region,
		arguments,
		modifiers: vec![],
		memory: None,
	};
	let independent = ids.op(call(unrelated, vec![]), &[], vec![]);
	entry(&mut program)?.instructions.extend([
		Instruction {
			order: Some(ids.order(0, 4)),
			..ids.op(
				K::CheckedTake {
					checks: vec![Check::Selection {
						register: 0,
						indices: vec![ids.value(1)],
					}],
				},
				&[1],
				vec![
					ids.def(2, LinearType::Held { width: 3, count: 1 }),
					ids.def(3, LinearType::Qubit),
				],
			)
		},
		ids.op(
			call(callee, vec![CallArgument::Quantum]),
			&[3],
			vec![ids.def(5, LinearType::Qubit)],
		),
		ids.op(K::PutHeld, &[2, 5], vec![ids.register(6, 3)]),
		independent.clone(),
	]);
	program.clone().verify(CompileLimits::default())?;
	for position in [3, 4] {
		let mut broken = program.clone();
		entry(&mut broken)?
			.instructions
			.insert(position, independent.clone());
		verify_true!(broken.verify(CompileLimits::default()).is_err())?;
	}
	Ok(())
}

#[gtest]
fn a_capture_cannot_require_incompatible_types_or_oracle_widths() -> Result<()> {
	let ids = Ids(ProgramId::fresh()?);
	let capture = |ty, result, before, after| Instruction {
		results: vec![Value {
			id: ids.value(result),
			ty: Type::Scalar(ty),
		}],
		order: Some(ids.order(before, after)),
		..ids.op(
			K::Capture {
				index: 0,
				ty: Type::Scalar(ty),
			},
			&[],
			vec![],
		)
	};
	let candidate = ids.program(
		&[],
		vec![
			capture(ScalarType::Bool, 1, 0, 1),
			capture(ScalarValue::parse_number("1")?.ty(), 2, 1, 2),
		],
		&[2],
	);
	verify_true!(candidate.verify(CompileLimits::default()).is_err())?;
	let mut candidate = ids.program(&[], vec![], &[0]);
	ids.declare(&mut candidate, &[Type::Qubit(1)], true);
	ids.declare(&mut candidate, &[Type::Qubit(1), Type::Qubit(1)], true);
	for region in candidate.regions.iter_mut().skip(1) {
		region.oracle = Some(OracleId::new(43));
	}
	verify_true!(candidate.verify(CompileLimits::default()).is_err())
}
