//! PROTOTYPE, throwaway. Prints the linear form for people to read.
use super::ir::{Bundle, Home, Index, LArg, LCallArg, LEdge, LOp, LProgram, LTerm, LTy, Lv};
use crate::ssa::{self, InstructionKind as K};
use std::fmt::Write as _;

fn args(list: &[LArg], program: &ssa::Program) -> String {
	list.iter()
		.map(|a| {
			let ty = match &a.ty {
				LTy::Qubit => "qubit".into(),
				LTy::Reg { width, out } if out.is_empty() => format!("qreg<{width}>"),
				LTy::Reg { width, out } => {
					let out = out.iter().map(ToString::to_string).collect::<Vec<_>>().join(",");
					format!("qreg<{width} without {out}>")
				}
				LTy::Held { width, count } => format!("held<{width}, {count} out>"),
				LTy::Order => "order".into(),
			};
			let name = match a.home {
				Home::Whole(s) => format!(" {}", program.slots[s.index()].name),
				Home::Element(s, i) => format!(" {}[{i}]", program.slots[s.index()].name),
				_ => String::new(),
			};
			format!("%{}: {ty}{name}", a.value)
		})
		.collect::<Vec<_>>()
		.join(", ")
}
fn lvs(list: &[Lv]) -> String {
	list.iter().map(|v| format!("%{v}")).collect::<Vec<_>>().join(", ")
}
fn bundles(list: &[Bundle]) -> String {
	list.iter()
		.map(|b| if b.len() == 1 { lvs(b) } else { format!("[{}]", lvs(b)) })
		.collect::<Vec<_>>()
		.join(", ")
}
pub fn show(linear: &LProgram, program: &ssa::Program) -> String {
	let mut s = String::new();
	let edge = |e: &LEdge| {
		let classical =
			e.classical.iter().skip(1).map(|v| format!("v{}", v.index())).collect::<Vec<_>>();
		format!("block{}({})", e.target.index(), [classical.join(", "), lvs(&e.linear)]
			.into_iter().filter(|t| !t.is_empty()).collect::<Vec<_>>().join("; "))
	};
	for region in &linear.regions {
		let _ = writeln!(s, "{} {}{}", if region.gate { "gate" } else { "region" },
			program.regions[region.id.index()].name, if region.ordered { "  (ordered)" } else { "" });
		for block in linear.blocks.iter().flatten().filter(|b| b.region == region.id) {
			let classical = block.classical.iter().skip(1).map(|v| format!("v{}", v.index()))
				.collect::<Vec<_>>().join(", ");
			let _ = writeln!(s, "  block{}({}{}{})", block.id.index(), classical,
				if classical.is_empty() || block.linear.is_empty() { "" } else { "; " },
				args(&block.linear, program));
			for i in &block.instructions {
				let power = |m: &[ssa::GateModifier]| m.iter().map(|m| match m {
					ssa::GateModifier::Inverse | ssa::GateModifier::Adjoint => "inv @ ".to_string(),
					ssa::GateModifier::Control { positive, count } =>
						format!("{}ctrl({count}) @ ", if *positive { "" } else { "neg" }),
					ssa::GateModifier::Power(v) => format!("pow(v{}) @ ", v.index()),
				}).collect::<String>();
				let op = match &i.op {
					LOp::Classical(c) => {
						let results = c.results.iter().filter(|r| r.ty != ssa::Type::Memory)
							.map(|r| format!("v{}", r.id.index())).collect::<Vec<_>>().join(", ");
						let kind = match &c.kind {
							K::Constant(v) => format!("const {}", v.to_i128().map_or_else(
								|_| v.to_f64().map_or_else(|_| format!("{v:?}"), |f| f.to_string()), |n| n.to_string())),
							K::Binary { operator, left, right } =>
								format!("{operator:?} v{}, v{}", left.index(), right.index()),
							K::RangeAdvance { current, .. } => format!("next of v{}", current.index()),
							K::Input { slot, .. } => format!("input {}", program.slots[slot.index()].name),
							K::Load { place, .. } => format!("load {}", program.slots[place.slot.index()].name),
							K::Store { place, value, .. } => format!("store {} = v{}", program.slots[place.slot.index()].name, value.index()),
							k => {
								let t = format!("{k:?}");
								t.split([' ', '{']).next().unwrap_or("").to_lowercase()
							}
						};
						if results.is_empty() { kind } else { format!("{results} = {kind}") }
					}
					LOp::Alloc { .. } => "allocate".into(),
					LOp::TakeStatic { reg, indices } => format!("take %{reg} at {indices:?}"),
					LOp::PutStatic { reg, elements } => format!("put {} into %{reg}",
						elements.iter().map(|(n, q)| format!("%{q} at {n}")).collect::<Vec<_>>().join(", ")),
					LOp::Take { regs, operands, proven } => format!("take{} {}",
						if *proven { "" } else { "?" },
						operands.iter().map(|(n, i)| match i {
							Index::Static(k) => format!("%{}[{k}]", regs[*n]),
							Index::Dynamic(v) => format!("%{}[v{}]", regs[*n], v.index()),
						}).collect::<Vec<_>>().join(", ")),
					LOp::Put { held, qubits } => format!("put {} back into %{held}", lvs(qubits)),
					LOp::Gate { gate, arguments, modifiers, operands } => format!("{}{}{} {}",
						power(modifiers), format!("{gate:?}").to_lowercase(),
						if arguments.is_empty() { String::new() } else { format!("({})",
							arguments.iter().map(|v| format!("v{}", v.index())).collect::<Vec<_>>().join(", ")) },
						bundles(operands)),
					LOp::Call { region, arguments, controls, modifiers, .. } => {
						let quantum = arguments.iter().filter_map(|a| match a {
							LCallArg::Quantum(b) => Some(b.clone()), LCallArg::Classical(_) => None })
							.chain(controls.iter().cloned()).collect::<Vec<_>>();
						format!("{}call {} {}", power(modifiers), program.regions[region.index()].name, bundles(&quantum))
					}
					LOp::Measure { operand, result } => format!("v{} = measure {}", result.index(), bundles(&[operand.clone()])),
					LOp::Reset { operand } => format!("reset {}", bundles(&[operand.clone()])),
					LOp::Barrier { operands } => format!("barrier {}", lvs(operands)),
					LOp::Payload { operands, .. } => format!("payload {}", lvs(operands)),
				};
				let order = i.order.map_or(String::new(), |(a, b)| format!("   [order %{a} -> %{b}]"));
				let results = args(&i.results, program);
				let _ = writeln!(s, "    {}{}{op}{order}", results, if results.is_empty() { "" } else { " = " });
			}
			let term = match &block.term {
				LTerm::Jump(e) => format!("jump {}", edge(e)),
				LTerm::Branch { condition, then_edge, else_edge } =>
					format!("if v{} then {} else {}", condition.index(), edge(then_edge), edge(else_edge)),
				LTerm::Exit { linear, .. } => format!("return {}", lvs(linear)),
			};
			let _ = writeln!(s, "    {term}");
		}
	}
	s
}
