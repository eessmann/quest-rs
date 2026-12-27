//! Sparse state vectors in physical bit order. Absent entries are exactly zero.
//! Each gate scatters its columns. No thresholding or phase normalization.
#![allow(
	clippy::arithmetic_side_effects,
	reason = "Bounded complex amplitudes and normalized columns"
)]

use super::C;
use crate::{
	GateKind,
	vm::{GateRequest, QuantumBackend},
};
use std::{collections::BTreeMap, f64::consts::FRAC_1_SQRT_2, io};

type State = Vec<(u64, C)>;

// The same column calculation covers sparse 64-qubit fixtures and dense
// 12-qubit rings. Only the accumulation table changes with register width.
enum Columns {
	Dense(Vec<C>),
	Sparse(BTreeMap<u64, C>),
}

impl Columns {
	fn new(width: usize) -> Self {
		if width <= 16 {
			Self::Dense(vec![C::ZERO; 1 << width])
		} else {
			Self::Sparse(BTreeMap::new())
		}
	}

	fn add(&mut self, index: u64, amplitude: C) -> io::Result<()> {
		let entry = match self {
			Self::Dense(values) => usize::try_from(index)
				.ok()
				.and_then(|i| values.get_mut(i))
				.ok_or_else(|| io::Error::other("out-of-range wire"))?,
			Self::Sparse(values) => values.entry(index).or_default(),
		};
		*entry += amplitude;
		Ok(())
	}

	fn finish(self) -> io::Result<State> {
		let state: State = match self {
			Self::Sparse(values) => values.into_iter().filter(|(_, v)| *v != C::ZERO).collect(),
			Self::Dense(values) => (0u64..)
				.zip(values)
				.filter(|(_, v)| *v != C::ZERO)
				.collect(),
		};
		if state.len() > 1 << 16 {
			return Err(io::Error::other("sparse reference state too large"));
		}
		Ok(state)
	}
}

#[derive(Debug, PartialEq, Clone)]
pub(super) enum Effect {
	Measure(usize, bool),
	Reset(usize, bool),
	DensityReset(usize),
}

#[derive(Clone)]
pub(super) struct Vector {
	width: usize,
	active: Option<&'static [usize]>,
	pub effects: Vec<Effect>,
	pub stream: u64,
	pub state: State,
}

pub(super) fn draw(stream: &mut u64) -> f64 {
	*stream = stream.wrapping_add(0x9e37_79b9_7f4a_7c15);
	let z = *stream;
	let z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
	let z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
	f64::from_bits(1.0f64.to_bits() | ((z ^ (z >> 31)) >> 12)) - 1.0
}

impl Vector {
	pub(super) fn new(width: usize, basis: u64, seed: u64) -> Self {
		Self {
			width,
			active: None,
			stream: seed,
			effects: Vec::new(),
			state: [(basis, C::ONE)].into(),
		}
	}

	// All other wires must remain untouched in the zero state.
	pub(super) fn on_wires(mut self, wires: &'static [usize]) -> Self {
		self.active = Some(wires);
		self
	}

	fn bit(&self, wire: usize) -> io::Result<u64> {
		let index = match self.active {
			Some(wires) => wires
				.iter()
				.position(|&id| id == wire)
				.ok_or_else(|| io::Error::other("unexpected active wire"))?,
			None => wire,
		};
		if index >= self.width {
			return Err(io::Error::other("wire outside allocated register"));
		}
		1_u64
			.checked_shl(u32::try_from(index).unwrap_or(u32::MAX))
			.ok_or_else(|| io::Error::other("wire exceeds the 64-qubit sparse backend"))
	}

	// One SplitMix64 draw for each projected qubit, even at probability 0 or 1.
	fn sample(&mut self, wire: usize) -> io::Result<bool> {
		let mask = self.bit(wire)?;
		let draw = draw(&mut self.stream);
		let probability = |one| {
			self.state
				.iter()
				.filter(|(i, _)| (*i & mask != 0) == one)
				.map(|(_, a)| a.norm_sqr())
				.sum::<f64>()
		};
		let (p0, p1) = (probability(false), probability(true));
		let outcome = draw * (p0 + p1) < p1;
		let length = if outcome { p1 } else { p0 }.sqrt();
		if !length.is_finite() || length == 0.0 {
			return Err(io::Error::other("invalid projection"));
		}
		self.state.retain_mut(|(i, a)| {
			*a /= length;
			(*i & mask != 0) == outcome
		});
		Ok(outcome)
	}

	pub(super) fn check(&self, expected: &[(u64, C)]) -> googletest::Result<()> {
		// The 100,000-H loop accumulates rounding in the vector norm.
		let norm_squared = self
			.state
			.iter()
			.map(|(_, entry)| entry.norm_sqr())
			.sum::<f64>();
		if !norm_squared.is_finite() || (norm_squared - 1.0).abs() > 2e-10 {
			return googletest::fail!("state vector squared norm {norm_squared}");
		}
		let actual: BTreeMap<_, _> = self.state.iter().copied().collect();
		let reference: BTreeMap<_, _> = expected.iter().copied().collect();
		for index in actual.keys().chain(reference.keys()) {
			let get = |state: &BTreeMap<u64, C>| state.get(index).copied().unwrap_or_default();
			let error = (get(&reference) - get(&actual)).norm();
			if !error.is_finite() || error > 2e-12 {
				return googletest::fail!(
					"basis {index}: expected {}, got {}",
					get(&reference),
					get(&actual)
				);
			}
		}
		Ok(())
	}
}

impl QuantumBackend for Vector {
	type Error = io::Error;

	fn apply_gate(&mut self, gate: GateRequest<'_>) -> io::Result<()> {
		enum Action {
			Phase(C),
			Swap(u64),
			Gate(u64, [C; 4]),
		}
		let mut mask = 0;
		let mut selected = 0;
		for control in gate.controls {
			let control_bit = self.bit(control.qubit)?;
			mask |= control_bit;
			if control.positive {
				selected |= control_bit;
			}
		}

		let action = match (gate.gate, gate.targets, gate.parameters) {
			(GateKind::GlobalPhase, [], &[angle]) => {
				Action::Phase(C::cis(if gate.inverse { -angle } else { angle }))
			}
			(GateKind::Swap, &[a, b], []) => Action::Swap(self.bit(a)? | self.bit(b)?),
			(_, &[wire], _) => Action::Gate(self.bit(wire)?, matrix(gate)?),
			_ => return Err(io::Error::other("invalid gate arity")),
		};
		let mut result = Columns::new(self.width);
		for &(index, amplitude) in &self.state {
			if index & mask != selected {
				result.add(index, amplitude)?;
				continue;
			}
			match action {
				Action::Phase(phase) => result.add(index, amplitude * phase)?,
				Action::Swap(pair) => {
					let swap = if (index & pair).is_power_of_two() {
						pair
					} else {
						0
					};
					result.add(index ^ swap, amplitude)?;
				}
				Action::Gate(target, [a, b, c, d]) => {
					let [low, high] = if index & target == 0 { [a, c] } else { [b, d] };
					result.add(index & !target, amplitude * low)?;
					result.add(index | target, amplitude * high)?;
				}
			}
		}
		self.state = result.finish()?;
		Ok(())
	}
	fn measure(&mut self, wire: usize) -> io::Result<bool> {
		let sample = self.sample(wire)?;
		self.effects.push(Effect::Measure(wire, sample));
		Ok(sample)
	}
	fn reset(&mut self, wire: usize) -> io::Result<()> {
		let sample = self.sample(wire)?;
		if sample {
			let mask = self.bit(wire)?;
			self.state = self.state.iter().map(|(i, a)| (i ^ mask, *a)).collect();
		}
		self.effects.push(Effect::Reset(wire, sample));
		Ok(())
	}
	fn barrier(&mut self, _: &[usize]) -> io::Result<()> {
		Ok(())
	}
}

pub(super) fn matrix(gate: GateRequest<'_>) -> io::Result<[C; 4]> {
	use GateKind::{
		Ccx, Cx, Cy, Cz, H, Id, Phase, Rx, Ry, Rz, S, Sdg, Sx, Sxdg, T, Tdg, U, X, Y, Z,
	};
	let (zero, one, imaginary) = (C::ZERO, C::ONE, C::I);
	let phase = |angle| [one, zero, zero, C::cis(angle)];
	let [a, b, c, d] = match (gate.gate, gate.parameters) {
		(Id, []) => [one, zero, zero, one],
		(X | Cx | Ccx, []) => [zero, one, one, zero],
		(Y | Cy, []) => [zero, -imaginary, imaginary, zero],
		(Z | Cz, []) => [one, zero, zero, -one],
		(H, []) => [one, one, one, -one].map(|v| v * FRAC_1_SQRT_2),
		(S, []) => [one, zero, zero, imaginary],
		(Sdg, []) => [one, zero, zero, -imaginary],
		(T, []) => phase(std::f64::consts::FRAC_PI_4),
		(Tdg, []) => phase(-std::f64::consts::FRAC_PI_4),
		(Sx | Sxdg, []) => {
			let d = C::new(0.5, if gate.gate == Sx { 0.5 } else { -0.5 });
			[d, d.conj(), d.conj(), d]
		}
		(Phase, &[angle]) => phase(angle),
		(Rx | Ry, &[angle]) => {
			let (s, c) = (angle / 2.0).sin_cos();
			let d = C::from(c);
			if gate.gate == Rx {
				[d, -imaginary * s, -imaginary * s, d]
			} else {
				[d, C::from(-s), C::from(s), d]
			}
		}
		(Rz, &[angle]) => [C::cis(-angle / 2.0), zero, zero, C::cis(angle / 2.0)],
		// The phase exp(i theta/2) is observable under a control.
		(U, &[theta, phi, lambda]) => {
			let (s, c) = (theta / 2.0).sin_cos();
			[
				C::from(c),
				-C::cis(lambda) * s,
				C::cis(phi) * s,
				C::cis(phi + lambda) * c,
			]
			.map(|v| C::cis(theta / 2.0) * v)
		}
		_ => return Err(io::Error::other("unsupported gate or parameters")),
	};
	Ok(if gate.inverse {
		[a.conj(), c.conj(), b.conj(), d.conj()]
	} else {
		[a, b, c, d]
	})
}
