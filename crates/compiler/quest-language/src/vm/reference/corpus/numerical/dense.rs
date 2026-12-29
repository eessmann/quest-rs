//! Bounded dense register for numerical fixtures through eight qubits.
#![allow(
	clippy::arithmetic_side_effects,
	reason = "Complex entries of small matrices and checked wire indices"
)]
use super::super::vector::{Effect, draw};
use super::{C, Mat, Plan, runner::Observations};
use crate::GateKind;
use crate::vm::{
	ChannelHandler, GateRequest, MatrixHandler, MatrixRequest, OracleHandler, OracleRequest,
	PayloadHandler, QuantumBackend, QuantumControl,
};
use googletest::{Result, prelude::*};
use quest_compile::{BoundGate, ControlState, Operation, OracleFragment, QuantumPayload};
use std::{collections::BTreeMap, io};

// A state vector must reject any reachable channel before effects.
// The register type also disambiguates the two 1 × 1 zero-wire states.
#[derive(Clone)]
pub(super) struct Dense<'a, const DENSITY: bool> {
	width: usize,
	oracles: &'a BTreeMap<usize, OracleFragment>,
	payloads: &'a BTreeMap<usize, QuantumPayload>,
	pub state: Mat<C>,
	stream: u64,
	effects: Vec<Effect>,
}

impl<const DENSITY: bool> Observations for Dense<'_, DENSITY> {
	fn check_progress(&self, reference: &Self) -> Result<()> {
		verify_eq!(self.effects, reference.effects)?;
		verify_eq!(self.stream, reference.stream)
	}
	fn check_state(&self, reference: &Self) -> Result<()> {
		self.check(&reference.state)
	}
}

impl<'a, const DENSITY: bool> Dense<'a, DENSITY> {
	pub(super) fn new(plan: &'a Plan, start: &[(usize, C)], stream: u64) -> Self {
		Self::from_banks(
			plan.num_qubits(),
			plan.oracle_captures(),
			plan.quantum_payloads(),
			start,
			stream,
		)
	}

	pub(super) fn from_banks(
		width: usize,
		oracles: &'a BTreeMap<usize, OracleFragment>,
		payloads: &'a BTreeMap<usize, QuantumPayload>,
		start: &[(usize, C)],
		stream: u64,
	) -> Self {
		let dim = 1 << width;
		let ket = Mat::from_fn(dim, 1, |i, _| {
			start
				.iter()
				.find(|(j, _)| i == *j)
				.map_or(C::ZERO, |(_, v)| *v)
		});
		let state = if DENSITY { &ket * ket.adjoint() } else { ket };
		Self {
			width,
			oracles,
			payloads,
			state,
			stream,
			effects: Vec::new(),
		}
	}

	pub(super) fn check(&self, expected: &Mat<C>) -> Result<()> {
		verify_eq!(self.state.shape(), expected.shape())?;
		for r in 0..expected.nrows() {
			for c in 0..expected.ncols() {
				let error = (self.state[(r, c)] - expected[(r, c)]).norm();
				if !error.is_finite() || error > 2e-12 {
					return googletest::fail!(
						"entry ({r},{c}) expected {}, got {}",
						expected[(r, c)],
						self.state[(r, c)]
					);
				}
			}
		}
		Ok(())
	}

	// Copy a local operator into every selected sector. The first target
	// names the least significant matrix bit, regardless of physical order.
	fn embed(
		&self,
		targets: &[usize],
		controls: &[QuantumControl],
		entry: impl Fn(usize, usize) -> C,
	) -> io::Result<Mat<C>> {
		let mut used = 0;
		for &wire in targets.iter().chain(controls.iter().map(|c| &c.qubit)) {
			if wire >= self.width || used & (1 << wire) != 0 {
				return Err(io::Error::other("bad numerical wire"));
			}
			used |= 1 << wire;
		}
		let mask = targets.iter().fold(0, |m, q| m | (1usize << q));
		let local = |i: usize| {
			targets
				.iter()
				.rev()
				.fold(0, |x, q| (x << 1) | ((i >> q) & 1))
		};
		let dim = self.state.nrows();
		Ok(Mat::from_fn(dim, dim, |r, c| {
			if (r ^ c) & !mask != 0 {
				C::ZERO
			} else if controls
				.iter()
				.all(|control| (c & (1 << control.qubit) != 0) == control.positive)
			{
				entry(local(r), local(c))
			} else {
				C::from(f64::from(r == c))
			}
		}))
	}

	fn evolved(&self, op: &Mat<C>) -> Mat<C> {
		let out = op * &self.state;
		// With no wires both representations are 1 × 1.
		if DENSITY { out * op.adjoint() } else { out }
	}

	fn bit(&self, wire: usize) -> io::Result<usize> {
		if wire >= self.width {
			return Err(io::Error::other("qubit out of range"));
		}
		Ok(1usize << wire)
	}

	fn sample(&mut self, wire: usize) -> io::Result<bool> {
		let mask = self.bit(wire)?;
		let probability = |one| {
			(0..self.state.nrows())
				.filter(|i| (i & mask != 0) == one)
				.map(|i| {
					if DENSITY {
						self.state[(i, i)].re
					} else {
						self.state[(i, 0)].norm_sqr()
					}
				})
				.sum::<f64>()
		};
		let (p0, p1) = (probability(false), probability(true));
		let bit = draw(&mut self.stream) * (p0 + p1) < p1;
		let weight = if bit { p1 } else { p0 };
		if !weight.is_finite() || weight <= 0.0 {
			return Err(io::Error::other("invalid projection"));
		}
		let scale = if DENSITY { weight } else { weight.sqrt() };
		let keep = |i: usize| (i & mask != 0) == bit;
		self.state = Mat::from_fn(self.state.nrows(), self.state.ncols(), |i, j| {
			if keep(i) && (!DENSITY || keep(j)) {
				self.state[(i, j)] / scale
			} else {
				C::ZERO
			}
		});
		Ok(bit)
	}

	fn oracle(&mut self, request: OracleRequest<'_>) -> io::Result<()> {
		let body = self
			.oracles
			.get(&request.capture)
			.ok_or_else(|| io::Error::other("missing oracle capture"))?;
		self.body(body, request.targets, request.controls, request.adjoint)
	}

	// Read the immutable operation list directly. An adjoint reverses the
	// traversal and conjugate-transposes each operation, including its phase.
	fn body(
		&mut self,
		body: &OracleFragment,
		wires: &[usize],
		outer: &[QuantumControl],
		adjoint: bool,
	) -> io::Result<()> {
		if body.num_qubits() != wires.len() {
			return Err(io::Error::other("oracle arity"));
		}
		let inverse = adjoint ^ body.is_adjoint();
		let mut operations = body.operations().iter();
		let wire = |i| {
			wires
				.get(i)
				.copied()
				.ok_or_else(|| io::Error::other("oracle wire"))
		};
		while let Some(operation) = if inverse {
			operations.next_back()
		} else {
			operations.next()
		} {
			let operands = operation.operands();
			let targets = operands
				.targets()
				.iter()
				.map(|q| wire(q.index()))
				.collect::<io::Result<Vec<_>>>()?;
			let mut controls = outer.to_vec();
			for control in operands.controls() {
				controls.push(QuantumControl {
					qubit: wire(control.qubit().index())?,
					positive: control.state() == ControlState::One,
				});
			}
			match operation {
				Operation::Oracle { fragment, .. } => {
					self.body(fragment, &targets, &controls, inverse)?;
				}
				Operation::Numerical { matrix, .. } => {
					let op = self.embed(&targets, &controls, |i, j| {
						if inverse {
							matrix.view()[(j, i)].conj()
						} else {
							matrix.view()[(i, j)]
						}
					})?;
					self.state = self.evolved(&op);
				}
				Operation::Gate { gate, .. } => {
					let parameters = gate.parameters().collect::<Vec<_>>();
					let gate = match gate {
						BoundGate::H => GateKind::H,
						BoundGate::X => GateKind::X,
						BoundGate::S => GateKind::S,
						BoundGate::Z => GateKind::Z,
						BoundGate::Rz(_) => GateKind::Rz,
						BoundGate::Ry(_) => GateKind::Ry,
						BoundGate::Rx(_) => GateKind::Rx,
						_ => return Err(io::Error::other("unsupported oracle gate")),
					};
					self.apply_gate(GateRequest {
						gate,
						targets: &targets,
						controls: &controls,
						parameters: &parameters,
						inverse,
					})?;
				}
				Operation::GlobalPhase { radians, .. } => self.apply_gate(GateRequest {
					gate: GateKind::GlobalPhase,
					targets: &[],
					controls: &controls,
					parameters: &[*radians],
					inverse,
				})?,
				_ => return Err(io::Error::other("unsupported oracle operation")),
			}
		}
		Ok(())
	}

	fn matrix(&mut self, request: MatrixRequest<'_>) -> io::Result<()> {
		let matrix = request.matrix.view();
		let op = self.embed(request.targets, request.controls, |i, j| {
			if request.adjoint {
				matrix[(j, i)].conj()
			} else {
				matrix[(i, j)]
			}
		})?;
		self.state = self.evolved(&op);
		Ok(())
	}

	fn mix<'b>(
		&mut self,
		targets: &[usize],
		operators: impl Iterator<Item = faer::MatRef<'b, C>>,
	) -> io::Result<()> {
		// Every K acts on the same input, including its off-diagonal entries.
		let mut out = Mat::<C>::zeros(self.state.nrows(), self.state.ncols());
		for k in operators {
			let op = self.embed(targets, &[], |i, j| k[(i, j)])?;
			out += self.evolved(&op);
		}
		self.state = out;
		Ok(())
	}

	fn payload(&mut self, capture: usize, wires: &[usize]) -> io::Result<()> {
		let payload = self
			.payloads
			.get(&capture)
			.ok_or_else(|| io::Error::other("missing payload"))?;
		if payload.num_wires() != wires.len() {
			return Err(io::Error::other("bad payload arity"));
		}
		match payload {
			QuantumPayload::Matrix {
				matrix,
				control_states,
			} => {
				let (controls, targets) = wires.split_at(control_states.len());
				let controls = controls
					.iter()
					.zip(control_states.iter())
					.map(|(&qubit, &positive)| QuantumControl { qubit, positive })
					.collect::<Vec<_>>();
				let op = self.embed(targets, &controls, |i, j| matrix.view()[(i, j)])?;
				self.state = self.evolved(&op);
				Ok(())
			}
			QuantumPayload::Channel(channel) if DENSITY => self.mix(
				wires,
				channel
					.operators()
					.iter()
					.map(quest_compile::NumericalOperator::view),
			),
			QuantumPayload::Channel(_) => {
				Err(io::Error::other("channel requires a density matrix"))
			}
		}
	}
}

impl<const DENSITY: bool> QuantumBackend for Dense<'_, DENSITY> {
	type Error = io::Error;
	const MATRIX: Option<MatrixHandler<Self>> = Some(Self::matrix);
	const CHANNEL: Option<ChannelHandler<Self>> = if DENSITY {
		Some(|backend, request| {
			backend.mix(
				request.targets,
				request
					.channel
					.operators()
					.iter()
					.map(crate::NumericalOperator::view),
			)
		})
	} else {
		None
	};
	const ORACLE: Option<OracleHandler<Self>> = Some(Self::oracle);
	const PAYLOAD: Option<PayloadHandler<Self>> = Some(Self::payload);
	fn apply_gate(&mut self, gate: GateRequest<'_>) -> io::Result<()> {
		let op = match (gate.gate, gate.parameters, gate.targets) {
			(GateKind::GlobalPhase, &[angle], []) => self.embed(&[], gate.controls, |_, _| {
				C::cis(if gate.inverse { -angle } else { angle })
			})?,
			(GateKind::Swap, [], [_, _]) => self.embed(gate.targets, gate.controls, |r, c| {
				C::from(f64::from(
					r == match c {
						1 => 2,
						2 => 1,
						_ => c,
					},
				))
			})?,
			(_, _, [_]) => {
				let [a, b, c, d] = super::super::vector::matrix(gate)?;
				self.embed(gate.targets, gate.controls, |i, j| match (i, j) {
					(0, 0) => a,
					(0, 1) => b,
					(1, 0) => c,
					_ => d,
				})?
			}
			_ => return Err(io::Error::other("unexpected gate shape")),
		};
		self.state = self.evolved(&op);
		Ok(())
	}
	fn measure(&mut self, wire: usize) -> io::Result<bool> {
		let bit = self.sample(wire)?;
		self.effects.push(Effect::Measure(wire, bit));
		Ok(bit)
	}

	fn reset(&mut self, wire: usize) -> io::Result<()> {
		let mask = self.bit(wire)?;
		let n = self.state.nrows();
		if DENSITY {
			// Trace out this bit and tensor with |0><0|, without sampling.
			self.state = Mat::from_fn(n, n, |i, j| {
				if (i | j) & mask == 0 {
					self.state[(i, j)] + self.state[(i | mask, j | mask)]
				} else {
					C::ZERO
				}
			});
			self.effects.push(Effect::DensityReset(wire));
		} else {
			let bit = self.sample(wire)?;
			if bit {
				self.state = Mat::from_fn(n, 1, |i, _| self.state[(i ^ mask, 0)]);
			}
			self.effects.push(Effect::Reset(wire, bit));
		}
		Ok(())
	}
	fn barrier(&mut self, _: &[usize]) -> io::Result<()> {
		Ok(())
	}
}
