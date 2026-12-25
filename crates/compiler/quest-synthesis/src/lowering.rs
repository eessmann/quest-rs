//! Elementary lowering by Gray paths and exact SU(2) commutators.
// All machine phase arithmetic is modulo eight on already-admitted exponents.
#![allow(clippy::arithmetic_side_effects, clippy::redundant_pub_crate)]
use crate::{Budget, Result, SynthesisError};
use quest_math::{BasisIndex, Gate, Operation, RowOperation};

pub(crate) struct Lowerer<'a> {
	out: Vec<Operation>,
	budget: &'a mut Budget,
}

impl<'a> Lowerer<'a> {
	pub(crate) const fn new(budget: &'a mut Budget) -> Self {
		Self {
			out: Vec::new(),
			budget,
		}
	}

	pub(crate) const fn len(&self) -> usize {
		self.out.len()
	}

	pub(crate) fn into_operations(self) -> Vec<Operation> {
		self.out
	}

	fn emit(&mut self, gate: Gate, targets: &[usize]) -> Result<()> {
		self.budget.output(self.out.len(), 1)?;
		self.out
			.try_reserve(1)
			.map_err(|_| SynthesisError::Budget {
				resource: "gate allocation",
			})?;
		self.out.push(Operation {
			gate,
			targets: targets.to_vec(),
			controls: Vec::new(),
		});
		Ok(())
	}

	fn one(&mut self, gate: Gate, target: usize) -> Result<()> {
		self.emit(gate, &[target])
	}

	fn phase(&mut self, target: usize, power: u8) -> Result<()> {
		match power & 7 {
			0 => Ok(()),
			1 => self.one(Gate::T, target),
			2 => self.one(Gate::S, target),
			3 => {
				self.one(Gate::S, target)?;
				self.one(Gate::T, target)
			}
			4 => self.one(Gate::Z, target),
			5 => {
				self.one(Gate::Z, target)?;
				self.one(Gate::T, target)
			}
			6 => self.one(Gate::Sdg, target),
			_ => self.one(Gate::Tdg, target),
		}
	}

	fn crz(&mut self, control: usize, target: usize, inverse: bool) -> Result<()> {
		if inverse {
			self.emit(Gate::Cx, &[control, target])?;
			self.one(Gate::T, target)?;
			self.emit(Gate::Cx, &[control, target])?;
			self.one(Gate::Tdg, target)
		} else {
			self.one(Gate::T, target)?;
			self.emit(Gate::Cx, &[control, target])?;
			self.one(Gate::Tdg, target)?;
			self.emit(Gate::Cx, &[control, target])
		}
	}

	fn controlled_iy(&mut self, controls: &[usize], target: usize, inverse: bool) -> Result<()> {
		self.one(Gate::Sdg, target)?;
		self.controlled_ix(controls, target, inverse)?;
		self.one(Gate::S, target)
	}

	// With A=iY and B=Rz(pi/2), H A B A^-1 B^-1 H = iX.
	// Controls split between A and B; if either set is false the commutator is I.
	fn controlled_ix(&mut self, controls: &[usize], target: usize, inverse: bool) -> Result<()> {
		self.budget.charge(1)?;
		match controls {
			[] => {
				self.one(if inverse { Gate::Y } else { Gate::Z }, target)?;
				self.one(if inverse { Gate::Z } else { Gate::Y }, target)
			}
			[control] => {
				self.one(if inverse { Gate::Sdg } else { Gate::S }, *control)?;
				self.emit(Gate::Cx, &[*control, target])
			}
			_ => {
				let (&last, rest) = controls
					.split_last()
					.ok_or(SynthesisError::Invalid("controlled iX split"))?;
				self.one(Gate::H, target)?;
				if inverse {
					self.controlled_iy(rest, target, true)?;
					self.crz(last, target, true)?;
					self.controlled_iy(rest, target, false)?;
					self.crz(last, target, false)?;
				} else {
					self.crz(last, target, true)?;
					self.controlled_iy(rest, target, true)?;
					self.crz(last, target, false)?;
					self.controlled_iy(rest, target, false)?;
				}
				self.one(Gate::H, target)
			}
		}
	}

	fn signed_ix(
		&mut self,
		pattern: usize,
		qubits: usize,
		target: usize,
		inverse: bool,
	) -> Result<()> {
		let controls = (0..qubits).filter(|&q| q != target).collect::<Vec<_>>();
		for &q in &controls {
			if pattern & (1 << q) == 0 {
				self.one(Gate::X, q)?;
			}
		}
		self.controlled_ix(&controls, target, inverse)?;
		for &q in controls.iter().rev() {
			if pattern & (1 << q) == 0 {
				self.one(Gate::X, q)?;
			}
		}
		Ok(())
	}

	fn local(&mut self, step: RowOperation, controls: &[usize], target: usize) -> Result<()> {
		match step {
			RowOperation::ImaginarySwap(_, _, inverse) => {
				self.controlled_ix(controls, target, inverse)
			}
			RowOperation::ImaginaryHadamard(_, _, m, inverse) => {
				self.phase(target, m)?;
				self.one(Gate::Sdg, target)?;
				self.one(Gate::H, target)?;
				self.one(Gate::Tdg, target)?;
				self.controlled_ix(controls, target, inverse)?;
				self.one(Gate::T, target)?;
				self.one(Gate::H, target)?;
				self.one(Gate::S, target)?;
				self.phase(target, (8 - m) & 7)
			}
			RowOperation::OppositePhase(_, _, power) => {
				// A T A^-1 T^-1 = diag(omega,omega^-1), with A=iX.
				for _ in 0..power {
					self.one(Gate::Tdg, target)?;
					self.controlled_ix(controls, target, true)?;
					self.one(Gate::T, target)?;
					self.controlled_ix(controls, target, false)?;
				}
				Ok(())
			}
			_ => Err(SynthesisError::Invalid("non-SU(2) local lowering")),
		}
	}

	fn two_level(&mut self, step: RowOperation, a: usize, b: usize, qubits: usize) -> Result<()> {
		let differences = (0..qubits)
			.filter(|q| (a ^ b) & (1 << q) != 0)
			.collect::<Vec<_>>();
		let (&target, path) = differences
			.split_last()
			.ok_or(SynthesisError::Invalid("identical basis indices"))?;
		let mut current = a;
		let mut swaps = Vec::new();
		for &bit in path {
			swaps.push((current, bit));
			self.signed_ix(current, qubits, bit, false)?;
			current ^= 1 << bit;
		}
		let controls = (0..qubits).filter(|&q| q != target).collect::<Vec<_>>();
		for &q in &controls {
			if current & (1 << q) == 0 {
				self.one(Gate::X, q)?;
			}
		}
		if current & (1 << target) != 0 {
			self.one(Gate::X, target)?;
		}
		let correction = u8::try_from((path.len() % 4) * 2)
			.map_err(|_| SynthesisError::Invalid("Gray phase"))?;
		self.phase(target, correction)?;
		self.local(step, &controls, target)?;
		self.phase(target, (8 - correction) & 7)?;
		if current & (1 << target) != 0 {
			self.one(Gate::X, target)?;
		}
		for &q in controls.iter().rev() {
			if current & (1 << q) == 0 {
				self.one(Gate::X, q)?;
			}
		}
		for &(pattern, bit) in swaps.iter().rev() {
			self.signed_ix(pattern, qubits, bit, true)?;
		}
		Ok(())
	}

	pub(crate) fn inverse_step(
		&mut self,
		step: RowOperation,
		qubits: usize,
		clean: bool,
	) -> Result<()> {
		match step {
			RowOperation::Hadamard(BasisIndex(0), BasisIndex(1)) if qubits == 1 => {
				self.one(Gate::H, 0)
			}
			RowOperation::Swap(BasisIndex(0), BasisIndex(1)) if qubits == 1 => self.one(Gate::X, 0),
			RowOperation::EmbeddedPhase { qubit, power } => self.phase(qubit, (8 - power) & 7),
			RowOperation::Phase(BasisIndex(row), power) => {
				let power = (8 - power) & 7;
				if qubits == 1 {
					if row == 0 {
						self.one(Gate::X, 0)?;
					}
					self.phase(0, power)?;
					if row == 0 {
						self.one(Gate::X, 0)?;
					}
					return Ok(());
				}
				if !clean {
					return Err(SynthesisError::Invalid("unbalanced no-ancilla phase"));
				}
				for q in 0..qubits {
					if row & (1 << q) == 0 {
						self.one(Gate::X, q)?;
					}
				}
				let controls = (0..qubits).collect::<Vec<_>>();
				self.controlled_ix(&controls, qubits, false)?;
				self.phase(qubits, power)?;
				self.controlled_ix(&controls, qubits, true)?;
				for q in (0..qubits).rev() {
					if row & (1 << q) == 0 {
						self.one(Gate::X, q)?;
					}
				}
				Ok(())
			}
			RowOperation::ImaginarySwap(BasisIndex(a), BasisIndex(b), inverse) => self.two_level(
				RowOperation::ImaginarySwap(BasisIndex(a), BasisIndex(b), !inverse),
				a,
				b,
				qubits,
			),
			RowOperation::ImaginaryHadamard(BasisIndex(a), BasisIndex(b), m, inverse) => self
				.two_level(
					RowOperation::ImaginaryHadamard(BasisIndex(a), BasisIndex(b), m, !inverse),
					a,
					b,
					qubits,
				),
			RowOperation::OppositePhase(BasisIndex(a), BasisIndex(b), m) => self.two_level(
				RowOperation::OppositePhase(BasisIndex(a), BasisIndex(b), (8 - m) & 7),
				a,
				b,
				qubits,
			),
			_ => Err(SynthesisError::Invalid("unsupported reduction generator")),
		}
	}
}
