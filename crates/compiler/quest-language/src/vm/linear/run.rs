//! PROTOTYPE, throwaway. Runs the linear form directly.
//!
//! Classical instructions go through the real engine. Qubits travel as values: a take
//! removes them from the register at run time, so using one twice stops the run.
use super::super::{
	Binding, Engine, Fault, Frame, GateBuffer, InterpreterLimits, OwnedGate, PreparedArgument,
	QuantumBackend, QuantumControl, QuantumKind, RunInputs, RuntimeCause, RuntimeContext,
	RuntimeError, RuntimeValue, Sink, VmResult, binding_address, bit_value, edge_values, get_value,
	read_address, scalar_value, set_value, validate_gate, validate_reference_aliases,
};
use super::ir::{Bundle, Index, LCallArg, LInst, LOp, LProgram, LTerm, LTy, Lv};
use crate::classical::ValueError;
use crate::ssa::{self, CallArgument, GateModifier, Interface, RegionId, SlotId, ValueId};
use crate::vm::ClassicalValue;
use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;

enum LVal {
	Qubit(usize),
	Reg(Vec<Option<usize>>),
	Held { reg: Vec<Option<usize>>, indices: Vec<usize> },
	Order,
}
type Env = HashMap<Lv, LVal>;

struct Machine<'a, B: QuantumBackend> {
	engine: Engine<'a, B>,
	program: &'a LProgram,
}

pub fn run<B: QuantumBackend>(
	verified: &ssa::VerifiedProgram,
	program: &LProgram,
	backend: &mut B,
	inputs: &RunInputs,
	limits: InterpreterLimits,
) -> Result<BTreeMap<String, ClassicalValue>, RuntimeError<B::Error>> {
	Engine::new(verified, backend, inputs, &[], limits)
		.and_then(|engine| Machine { engine, program }.entry())
		.map_err(|fault: Box<Fault<B::Error>>| (*fault).finish())
}

fn move_out(env: &mut Env, value: Lv) -> LVal {
	env.remove(&value).expect("a linear value was used twice or never made")
}
fn physical(env: &mut Env, bundle: &Bundle) -> Vec<usize> {
	bundle
		.iter()
		.flat_map(|v| match move_out(env, *v) {
			LVal::Qubit(q) => vec![q],
			LVal::Reg(r) => r.into_iter().map(|q| q.expect("register is not whole")).collect(),
			_ => panic!("operand is not quantum"),
		})
		.collect()
}
/// Give qubits back in the shape the result types ask for.
fn give(env: &mut Env, results: &[super::ir::LArg], qubits: impl IntoIterator<Item = usize>) {
	let mut qubits = qubits.into_iter();
	for r in results {
		let value = match &r.ty {
			LTy::Qubit => LVal::Qubit(qubits.next().unwrap()),
			LTy::Reg { width, .. } => LVal::Reg(qubits.by_ref().take(*width).map(Some).collect()),
			LTy::Order => LVal::Order,
			LTy::Held { .. } => panic!("held register given back"),
		};
		env.insert(r.value, value);
	}
	assert!(qubits.next().is_none(), "a qubit was lost");
}

impl<B: QuantumBackend> Machine<'_, B> {
	fn entry(mut self) -> VmResult<BTreeMap<String, ClassicalValue>, B::Error> {
		let entry = self.program.entry;
		let mut frame = self.engine.make_frame(entry)?;
		self.blocks(&mut frame, vec![], &mut Sink::Backend)?;
		let mut outputs = BTreeMap::new();
		for slot in self.engine.program.slots.iter() {
			if slot.region == entry && slot.interface == Interface::Output {
				let binding = frame.slots[slot.id.index()].as_ref().unwrap();
				let value = read_address(&binding_address(binding))
					.map_err(|cause| self.engine.fault(cause))?;
				let RuntimeValue::Classical(value) = value else { panic!("output is quantum") };
				outputs.insert(slot.name.clone(), value);
			}
		}
		Ok(outputs)
	}
	/// Returns the region's value and its qubits, back in signature order.
	fn region(
		&mut self,
		region: RegionId,
		bindings: Vec<(SlotId, Binding)>,
		qubits: Vec<Vec<usize>>,
		sink: &mut Sink<'_>,
	) -> VmResult<(Option<RuntimeValue>, Vec<usize>), B::Error> {
		let mut frame = self.engine.make_frame(region)?;
		for (slot, binding) in bindings {
			frame.slots[slot.index()] = Some(binding);
		}
		// Block arguments are in slot order; the call gave signature order.
		let signature = &self.program.regions[region.index()].quantum;
		let widths = qubits.iter().map(Vec::len).collect::<Vec<_>>();
		let mut order = (0..signature.len()).collect::<Vec<_>>();
		order.sort_by_key(|n| signature[*n].0);
		let flat = order.iter().flat_map(|n| qubits[*n].clone()).collect();
		let (value, back) = self.blocks(&mut frame, flat, sink)?;
		let mut back = back.into_iter();
		let mut parts = vec![vec![]; widths.len()];
		for n in order {
			parts[n] = back.by_ref().take(widths[n]).collect();
		}
		Ok((value, parts.concat()))
	}
	fn blocks(
		&mut self,
		frame: &mut Frame,
		qubits: Vec<usize>,
		sink: &mut Sink<'_>,
	) -> VmResult<(Option<RuntimeValue>, Vec<usize>), B::Error> {
		let program = self.program;
		let mut id = program.regions[frame.region.index()].entry;
		let mut classical = vec![RuntimeValue::Memory];
		let mut env = Env::new();
		give(&mut env, &program.blocks[id.index()].as_ref().unwrap().linear, qubits);
		loop {
			self.engine.charge(1)?;
			let block = program.blocks[id.index()].as_ref().unwrap();
			self.engine.context.push(RuntimeContext { region: frame.region, block: id });
			for (value, given) in block.classical.iter().zip(std::mem::take(&mut classical)) {
				set_value(frame, *value, given).map_err(|cause| self.engine.fault(cause))?;
			}
			for i in &block.instructions {
				self.engine.charge(1)?;
				if let Err(mut error) = self.instruction(i, frame, &mut env, sink) {
					error.span = i.span;
					return Err(error);
				}
			}
			let edge = match &block.term {
				LTerm::Jump(e) => e,
				LTerm::Branch { condition, then_edge, else_edge } => {
					let taken = scalar_value(frame, *condition)
						.and_then(|v| v.to_bool().map_err(RuntimeCause::Value))
						.map_err(|cause| self.engine.fault(cause))?;
					if taken { then_edge } else { else_edge }
				}
				LTerm::Exit { value, linear } => {
					let value = value
						.map(|v| get_value(frame, v))
						.transpose()
						.map_err(|cause| self.engine.fault(cause))?;
					let mut back = vec![];
					for v in linear {
						if matches!(env.get(v), Some(LVal::Order)) {
							env.remove(v);
						} else {
							back.extend(physical(&mut env, &vec![*v]));
						}
					}
					assert!(env.is_empty(), "a linear value was dropped");
					self.engine.context.pop();
					return Ok((value, back));
				}
			};
			classical = edge_values(frame, &ssa::Edge {
				target: edge.target,
				arguments: edge.classical.clone(),
			})
			.map_err(|cause| self.engine.fault(cause))?;
			let moved = edge.linear.iter().map(|v| move_out(&mut env, *v)).collect::<Vec<_>>();
			assert!(env.is_empty(), "a linear value was dropped");
			id = edge.target;
			let next = program.blocks[id.index()].as_ref().unwrap();
			env.extend(next.linear.iter().map(|a| a.value).zip(moved));
			self.engine.context.pop();
		}
	}
	fn instruction(
		&mut self,
		i: &LInst,
		frame: &mut Frame,
		env: &mut Env,
		sink: &mut Sink<'_>,
	) -> VmResult<(), B::Error> {
		if let Some((before, after)) = i.order {
			move_out(env, before);
			env.insert(after, LVal::Order);
		}
		match &i.op {
			LOp::Classical(c) => self.engine.execute_instruction(frame, c, sink)?,
			LOp::Alloc { slot, .. } => {
				let qubits = self.engine.qubit_offsets[slot].clone();
				give(env, &i.results, qubits);
			}
			LOp::TakeStatic { reg, indices } => {
				let LVal::Reg(mut reg) = move_out(env, *reg) else { panic!("not a register") };
				for (index, r) in indices.iter().zip(&i.results) {
					let q = reg[*index].take().expect("element already taken");
					env.insert(r.value, LVal::Qubit(q));
				}
				env.insert(i.results[indices.len()].value, LVal::Reg(reg));
			}
			LOp::PutStatic { reg, elements } => {
				let LVal::Reg(mut reg) = move_out(env, *reg) else { panic!("not a register") };
				for (index, q) in elements {
					let LVal::Qubit(q) = move_out(env, *q) else { panic!("not a qubit") };
					assert!(reg[*index].replace(q).is_none(), "slot was not empty");
				}
				env.insert(i.results[0].value, LVal::Reg(reg));
			}
			LOp::Take { regs, operands, proven } => {
				let mut regs = regs
					.iter()
					.map(|r| match move_out(env, *r) {
						LVal::Reg(r) => (r, vec![]),
						_ => panic!("not a register"),
					})
					.collect::<Vec<_>>();
				let mut fail = |cause| {
					assert!(!proven, "a take shown to be safe failed");
					Err(self.engine.fault(cause))
				};
				for (n, index) in operands {
					let index = match index {
						Index::Static(k) => *k,
						Index::Dynamic(v) => {
							let width = regs[*n].0.len();
							match scalar_value(frame, *v)
								.and_then(|v| v.to_index(width).map_err(RuntimeCause::Value))
							{
								Ok(k) => k,
								Err(cause) => return fail(cause),
							}
						}
					};
					regs[*n].1.push(index);
				}
				if regs.iter().any(|(_, k)| (1..k.len()).any(|n| k[..n].contains(&k[n]))) {
					return fail(RuntimeCause::Alias);
				}
				let mut position = vec![0; regs.len()];
				for ((n, _), r) in operands.iter().zip(&i.results) {
					let index = regs[*n].1[position[*n]];
					position[*n] += 1;
					let q = regs[*n].0[index].take().expect("element already taken");
					env.insert(r.value, LVal::Qubit(q));
				}
				for ((reg, indices), r) in regs.into_iter().zip(&i.results[operands.len()..]) {
					env.insert(r.value, LVal::Held { reg, indices });
				}
			}
			LOp::Put { held, qubits } => {
				let LVal::Held { mut reg, indices } = move_out(env, *held) else {
					panic!("not held")
				};
				for (index, q) in indices.into_iter().zip(qubits) {
					let LVal::Qubit(q) = move_out(env, *q) else { panic!("not a qubit") };
					assert!(reg[index].replace(q).is_none(), "slot was not empty");
				}
				env.insert(i.results[0].value, LVal::Reg(reg));
			}
			LOp::Gate { gate, arguments, modifiers, operands } => {
				let operands =
					operands.iter().map(|b| physical(env, b)).collect::<Vec<_>>();
				self.gate(*gate, arguments, modifiers, &operands, frame, sink)?;
				give(env, &i.results, operands.concat());
			}
			LOp::Measure { operand, result } => {
				let qubits = physical(env, operand);
				let mut bits = vec![];
				for q in &qubits {
					let bit = self.engine.backend.measure(*q);
					bits.push(bit.map_err(|e| self.engine.fault(RuntimeCause::Backend(e)))?);
				}
				let value = bit_value(&bits).map_err(|cause| self.engine.fault(cause))?;
				set_value(frame, *result, RuntimeValue::Classical(ClassicalValue::Scalar(value)))
					.map_err(|cause| self.engine.fault(cause))?;
				give(env, &i.results, qubits);
			}
			LOp::Reset { operand } => {
				let qubits = physical(env, operand);
				for q in &qubits {
					let done = self.engine.backend.reset(*q);
					done.map_err(|e| self.engine.fault(RuntimeCause::Backend(e)))?;
				}
				give(env, &i.results, qubits);
			}
			LOp::Barrier { operands } => {
				let qubits = physical(env, operands);
				give(env, &i.results, qubits);
			}
			LOp::Payload { .. } => return Err(self.engine.fault(RuntimeCause::Unsupported("payload"))),
			LOp::Call { region, arguments, controls, modifiers, result } => {
				let (value, back) =
					self.call(*region, arguments, controls, modifiers, frame, env, sink)?;
				if let (Some(id), Some(value)) = (result, value) {
					set_value(frame, *id, value).map_err(|cause| self.engine.fault(cause))?;
				}
				give(env, &i.results, back);
			}
		}
		if let Some(memory) = i.memory {
			set_value(frame, memory, RuntimeValue::Memory)
				.map_err(|cause| self.engine.fault(cause))?;
		}
		Ok(())
	}
	/// The lane loop of today's `execute_gate`, on qubits instead of places.
	fn gate(
		&mut self,
		gate: crate::GateKind,
		arguments: &[ValueId],
		modifiers: &[GateModifier],
		operands: &[Vec<usize>],
		frame: &Frame,
		sink: &mut Sink<'_>,
	) -> VmResult<(), B::Error> {
		let parameters = arguments
			.iter()
			.map(|v| {
				let value = scalar_value(frame, *v)?.to_f64().map_err(RuntimeCause::Value)?;
				if value.is_finite() {
					Ok(value)
				} else {
					Err(RuntimeCause::Value(ValueError::NonFinite))
				}
			})
			.collect::<Result<Vec<_>, _>>()
			.map_err(|cause| self.engine.fault(cause))?;
		let modifier = self.engine.modifier_values(frame, modifiers)?;
		let definition = gate.definition();
		let explicit = modifier.controls.len();
		let width = operands.iter().map(Vec::len).max().unwrap_or(1);
		for _ in 0..modifier.repetitions {
			for lane in 0..width {
				self.engine.charge(1)?;
				let selected = operands
					.iter()
					.map(|o| o[if o.len() == 1 { 0 } else { lane }])
					.collect::<Vec<_>>();
				let count = explicit + definition.intrinsic_controls;
				let controls = selected[..count]
					.iter()
					.enumerate()
					.map(|(n, q)| QuantumControl {
						qubit: *q,
						positive: modifier.controls.get(n).copied().unwrap_or(true),
					})
					.collect::<Vec<_>>();
				let targets = selected[count..].to_vec();
				validate_gate(gate, &parameters, &targets, &controls)
					.map_err(|cause| self.engine.fault(cause))?;
				self.engine.dispatch(
					Cow::Owned(OwnedGate {
						kind: QuantumKind::Builtin(gate),
						parameters: parameters.clone(),
						targets,
						controls,
						inverse: modifier.inverse,
					}),
					sink,
					None,
				)?;
			}
		}
		Ok(())
	}
	#[allow(clippy::too_many_arguments)]
	fn call(
		&mut self,
		region: RegionId,
		arguments: &[LCallArg],
		controls: &[Bundle],
		modifiers: &[GateModifier],
		frame: &Frame,
		env: &mut Env,
		sink: &mut Sink<'_>,
	) -> VmResult<(Option<RuntimeValue>, Vec<usize>), B::Error> {
		let callee = &self.engine.program.regions[region.index()];
		let (gate, oracle, parameters) =
			(callee.gate, callee.oracle.is_some(), callee.parameters.clone());
		assert!(!oracle, "the prototype does not run oracles");
		let mut prepared = vec![];
		let mut quantum = vec![];
		for (argument, slot) in arguments.iter().zip(parameters) {
			let binding = match argument {
				LCallArg::Quantum(b) => {
					quantum.push(physical(env, b));
					continue;
				}
				LCallArg::Classical(CallArgument::Value(v)) => {
					let value = get_value(frame, *v).map_err(|cause| self.engine.fault(cause))?;
					(Binding::Owned(Rc::new(RefCell::new(Some(value)))), false)
				}
				LCallArg::Classical(CallArgument::Reference { place, mutable }) => {
					(Binding::Reference(self.engine.resolve_place(frame, place)?), *mutable)
				}
			};
			prepared.push(PreparedArgument {
				slot,
				binding: binding.0,
				mutable: binding.1,
				broadcast_qubit: false,
			});
		}
		validate_reference_aliases(&prepared, &[]).map_err(|cause| self.engine.fault(cause))?;
		let bindings =
			|| prepared.iter().map(|p| (p.slot, p.binding.clone())).collect::<Vec<_>>();
		if !gate {
			return self.region(region, bindings(), quantum, sink);
		}
		let modifier = self.engine.modifier_values(frame, modifiers)?;
		let controls = controls.iter().map(|b| physical(env, b)).collect::<Vec<_>>();
		let width = quantum
			.iter()
			.chain(&controls)
			.map(Vec::len)
			.max()
			.unwrap_or(1);
		let mut buffer = GateBuffer::default();
		for lane in 0..width {
			let pick = |b: &Vec<usize>| b[if b.len() == 1 { 0 } else { lane }];
			let first = buffer.requests.len();
			let lanes = quantum.iter().map(|b| vec![pick(b)]).collect();
			self.region(region, bindings(), lanes, &mut Sink::Buffer(&mut buffer))?;
			let selected = controls
				.iter()
				.zip(&modifier.controls)
				.map(|(b, positive)| QuantumControl { qubit: pick(b), positive: *positive })
				.collect::<Vec<_>>();
			self.engine.add_external_controls(&mut buffer, first, &selected)?;
		}
		if modifier.inverse {
			buffer.requests.reverse();
			for request in &mut buffer.requests {
				request.inverse = !request.inverse;
			}
		}
		self.engine.replay(&buffer.requests, modifier.repetitions, sink)?;
		self.engine.storage_used = self.engine.storage_used.saturating_sub(buffer.bytes);
		Ok((None, quantum.into_iter().chain(controls).flatten().collect()))
	}
}
