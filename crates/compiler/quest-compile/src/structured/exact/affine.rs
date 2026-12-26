//! Exact algebraic cancellation, Clifford+T affine synthesis, and quarter-turn lowering.
use super::{
	Budget, ResolvedGate, Result, StructuredQuantumOptions, StructuredQuantumReport, Wire,
	resolve::{canonical, self_inverse},
};
use crate::{AffinePhaseOperation as A, Cnot, LanguageError, LinearOptions, ParityOptions, RBig};
use quest_language::{GateKind as G, ssa::Place};
use std::collections::BTreeMap;

pub(super) fn inverses(left: &ResolvedGate, right: &ResolvedGate) -> bool {
	// A shortened window can end in a freshly synthesized Sdg or Tdg.
	// Compare the same canonical form as a resolved source instruction.
	let (a, first_inverse) = canonical(left.gate, left.inverse);
	let (b, second_inverse) = canonical(right.gate, right.inverse);
	a == b
		&& left.parameters == right.parameters
		&& left.wires == right.wires
		&& left.controls == right.controls
		&& (self_inverse(a) || first_inverse != second_inverse)
}
pub(super) fn commute(left: &ResolvedGate, right: &ResolvedGate) -> bool {
	(crate::optimize::diagonal(left.gate) && crate::optimize::diagonal(right.gate))
		|| !left.wires.iter().any(|wire| right.wires.contains(wire))
}
pub(super) fn cancel(
	input: Vec<ResolvedGate>,
	budget: &mut Budget,
	report: &mut StructuredQuantumReport,
) -> Result<Vec<ResolvedGate>> {
	let mut output: Vec<ResolvedGate> = vec![];
	for gate in input {
		if gate.gate == G::Id {
			report.identities_removed = report
				.identities_removed
				.checked_add(1)
				.ok_or(LanguageError::Budget("quantum report"))?;
			continue;
		}
		let mut previous = None;
		for (index, candidate) in output.iter().enumerate().rev().take(128) {
			budget.charge(1)?;
			if inverses(candidate, &gate) {
				previous = Some(index);
				break;
			}
			if !commute(candidate, &gate) {
				break;
			}
		}
		if let Some(index) = previous {
			output.remove(index);
			report.inverse_pairs = report
				.inverse_pairs
				.checked_add(1)
				.ok_or(LanguageError::Budget("quantum report"))?;
		} else {
			output.push(gate);
		}
	}
	Ok(output)
}
pub(super) fn affine(gate: &ResolvedGate, wires: &BTreeMap<Wire, usize>) -> Option<A> {
	if !gate.arguments.is_empty() {
		return None;
	}
	let target = *wires.get(gate.wires.last()?)?;
	match (gate.gate, gate.controls.as_slice()) {
		(G::X, [true]) => Some(A::Cnot(Cnot {
			control: *wires.get(gate.wires.first()?)?,
			target,
		})),
		(G::X, []) => Some(A::X { target }),
		(G::Z | G::S | G::T, []) => Some(A::Phase {
			target,
			coefficient: RBig::from_parts_signed(
				if gate.inverse { (-1).into() } else { 1.into() },
				match gate.gate {
					G::Z => 1,
					G::S => 2,
					_ => 4,
				}
				.into(),
			),
		}),
		_ => None,
	}
}
pub fn exact_gate(
	kind: G,
	targets: &[usize],
	wires: &[(Wire, Option<&Place>)],
	source: &ResolvedGate,
) -> Result<ResolvedGate> {
	let mut result = source.clone();
	result.gate = kind;
	result.arguments.clear();
	result.parameters.clear();
	result.controls.clear();
	result.inverse = false;
	result.wires.clear();
	result.places.clear();
	for target in targets {
		let (wire, place) = wires.get(*target).ok_or(crate::Error::InvalidId)?;
		result.wires.push(*wire);
		if let Some(place) = *place {
			result.places.push(place.clone());
		}
	}
	Ok(result)
}
pub fn quarter_turns(value: &RBig) -> Option<usize> {
	let quarters = std::ops::Mul::mul(value, RBig::from(4));
	if !quarters.denominator().is_one() {
		return None;
	}
	usize::try_from(quarters.numerator())
		.ok()
		.filter(|value| *value < 8)
}
pub(super) fn emit_phase(
	quarter: usize,
	target: usize,
	wires: &[(Wire, Option<&Place>)],
	source: &ResolvedGate,
) -> Result<Vec<ResolvedGate>> {
	let kinds: &[G] = match quarter {
		0 => &[],
		1 => &[G::T],
		2 => &[G::S],
		3 => &[G::S, G::T],
		4 => &[G::Z],
		5 => &[G::Z, G::T],
		6 => &[G::Sdg],
		7 => &[G::Tdg],
		_ => return Err(LanguageError::Unsupported("non-Clifford phase output").into()),
	};
	kinds
		.iter()
		.map(|&kind| exact_gate(kind, &[target], wires, source))
		.collect()
}
pub fn lower_affine(
	input: &[A],
	wires: &[(Wire, Option<&Place>)],
	source: &ResolvedGate,
	cap: usize,
) -> Result<Option<Vec<ResolvedGate>>> {
	let mut output = vec![];
	for operation in input {
		match operation {
			A::X { target } => output.push(exact_gate(G::X, &[*target], wires, source)?),
			A::Cnot(cnot) => {
				let mut gate = exact_gate(G::X, &[cnot.control, cnot.target], wires, source)?;
				gate.controls.push(true);
				output.push(gate);
			}
			A::Phase {
				target,
				coefficient,
			} => {
				let Some(quarter) = quarter_turns(coefficient) else {
					return Ok(None);
				};
				output.extend(emit_phase(quarter, *target, wires, source)?);
			}
			A::GlobalPhase { coefficient } => {
				let Some(quarter) = quarter_turns(coefficient) else {
					return Ok(None);
				};
				if wires.is_empty() {
					return Ok(None);
				}
				// (S H)^3 = exp(i*pi/4) I, chronological H,S,H,S,H,S.
				for _ in 0..quarter {
					for kind in [G::H, G::S, G::H, G::S, G::H, G::S] {
						output.push(exact_gate(kind, &[0], wires, source)?);
					}
				}
			}
			A::Rz { .. } => return Ok(None),
		}
		if output.len() >= cap {
			return Ok(None);
		}
	}
	Ok(Some(output))
}
pub(super) fn resynthesize(
	input: &[ResolvedGate],
	options: StructuredQuantumOptions,
	budget: &mut Budget,
	report: &mut StructuredQuantumReport,
) -> Result<Vec<ResolvedGate>> {
	let mut output = vec![];
	let mut offset = 0;
	while let Some(first) = input.get(offset) {
		let mut map = BTreeMap::new();
		let mut places = vec![];
		let mut operations = vec![];
		for gate in input.iter().skip(offset) {
			budget.charge(1)?;
			if !gate.arguments.is_empty()
				|| !matches!(
					(gate.gate, gate.controls.as_slice()),
					(G::X, [] | [true]) | (G::Z | G::S | G::T, [])
				) {
				break;
			}
			// The wire determines the proof. Only the pre-switch publisher
			// also needs its source operand for emission.
			for (index, wire) in gate.wires.iter().enumerate() {
				if !map.contains_key(wire) {
					map.insert(*wire, places.len());
					places.push((*wire, gate.places.get(index)));
				}
			}
			let Some(operation) = affine(gate, &map) else {
				break;
			};
			if !options.parity && !matches!(operation, A::Cnot(_)) {
				break;
			}
			operations.push(operation);
		}
		if operations.is_empty() {
			output.push(first.clone());
			offset = offset
				.checked_add(1)
				.ok_or(LanguageError::Budget("quantum offset"))?;
			continue;
		}
		let width = places.len();
		let remaining = budget
			.limit
			.checked_sub(budget.used)
			.ok_or(crate::Error::WorkLimit)?;
		let linear = LinearOptions {
			max_work: remaining.min(options.linear.max_work),
			..options.linear
		};
		// Bound adapter work conservatively before invocation, including both
		// matrix syntheses/replays and coefficient arithmetic for quarter turns.
		let forecast = width
			.checked_mul(width)
			.and_then(|n| n.checked_mul(16))
			.and_then(|n| n.checked_add(operations.len().checked_mul(128)?))
			.ok_or(crate::Error::WorkLimit)?;
		budget.charge(forecast)?;
		let result = if options.parity {
			crate::fold_parity(
				width,
				&operations,
				ParityOptions {
					linear,
					max_coefficient_bits: 64,
				},
			)?
			.operations()
			.to_vec()
		} else {
			let cnots: Vec<_> = operations
				.iter()
				.filter_map(|op| {
					if let A::Cnot(cnot) = op {
						Some(*cnot)
					} else {
						None
					}
				})
				.collect();
			crate::synthesize_cnot(width, &cnots, linear)?
				.gates()
				.iter()
				.copied()
				.map(A::Cnot)
				.collect()
		};
		let end = offset
			.checked_add(operations.len())
			.ok_or(LanguageError::Budget("quantum offset"))?;
		if let Some(candidate) = lower_affine(&result, &places, first, operations.len())? {
			if candidate.len() < operations.len() {
				output.extend(candidate);
				report.resynthesized_windows = report
					.resynthesized_windows
					.checked_add(1)
					.ok_or(LanguageError::Budget("quantum report"))?;
			} else {
				output.extend_from_slice(input.get(offset..end).ok_or(crate::Error::InvalidId)?);
			}
		} else {
			output.extend_from_slice(input.get(offset..end).ok_or(crate::Error::InvalidId)?);
		}
		offset = end;
	}
	Ok(output)
}
