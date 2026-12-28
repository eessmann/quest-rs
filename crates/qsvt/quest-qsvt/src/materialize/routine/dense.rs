use super::{C, ControlState, Error, GateKind, NumericalPolicy, matrix};
use crate::Result;
use faer::{Mat, MatRef};
use std::ops::{Add, Mul, Neg};

pub(super) type Matrix = Mat<C>;

pub(super) fn identity(width: usize, policy: NumericalPolicy) -> Result<Matrix> {
	let dimension = bit(width)?;
	policy.check(dimension, dimension, 6)?;
	matrix::allocate(dimension, dimension, policy, |r, c| {
		C::from(f64::from(r == c))
	})
}

pub(super) fn bit(position: usize) -> Result<usize> {
	u32::try_from(position)
		.ok()
		.and_then(|q| 1usize.checked_shl(q))
		.ok_or(Error::Budget("dense qubit width"))
}

// Each dense matrix dimension fits in an address. The ordered target masks
// therefore need at most one entry per address bit.
const WIDTH: usize = 64;
const _: () = assert!(usize::BITS <= 64);
pub(super) struct Wires {
	bits: [usize; WIDTH],
	len: usize,
	mask: usize,
	on: usize,
}

impl Default for Wires {
	fn default() -> Self {
		Self {
			bits: [0; WIDTH],
			len: 0,
			mask: 0,
			on: 0,
		}
	}
}

impl Wires {
	pub fn of(wires: impl IntoIterator<Item = usize>) -> Result<Self> {
		let mut result = Self::default();
		for q in wires {
			result.push(q)?;
		}
		Ok(result)
	}
	pub const fn len(&self) -> usize {
		self.len
	}
	pub fn control(&mut self, q: usize, state: ControlState) -> Result<()> {
		self.push(q)?;
		self.suffix(&[state])
	}

	pub fn push(&mut self, position: usize) -> Result<()> {
		*self
			.bits
			.get_mut(self.len)
			.ok_or(Error::Budget("target count"))? = bit(position)?;
		self.len = self.len.saturating_add(1);
		Ok(())
	}

	pub fn suffix(&mut self, signs: &[ControlState]) -> Result<()> {
		for &sign in signs.iter().rev() {
			self.len = self
				.len
				.checked_sub(1)
				.ok_or(Error::Encoding("control suffix"))?;
			let &wire = self
				.bits
				.get(self.len)
				.ok_or(Error::Encoding("control wire"))?;
			self.mask |= wire;
			if sign == ControlState::One {
				self.on |= wire;
			}
		}
		Ok(())
	}

	pub fn apply(
		&self,
		operator: MatRef<'_, C>,
		output: &mut Matrix,
		policy: NumericalPolicy,
	) -> Result<()> {
		let previous = matrix::snapshot(output.as_ref(), policy)?;
		let targets = self
			.bits
			.get(..self.len)
			.ok_or(Error::Encoding("target width"))?;
		for row in 0..output.nrows() {
			if row & self.mask != self.on {
				continue;
			}
			let mut local = 0;
			let mut base = row;
			for (index, &wire) in targets.iter().enumerate() {
				if row & wire != 0 {
					local |= bit(index)?;
				}
				base &= !wire;
			}
			for col in 0..output.ncols() {
				output[(row, col)] = C::default();
			}
			for i in 0..operator.ncols() {
				let mut source = base;
				for (index, &wire) in targets.iter().enumerate() {
					if i & bit(index)? != 0 {
						source |= wire;
					}
				}
				let value = operator[(local, i)];
				for col in 0..output.ncols() {
					output[(row, col)] =
						finite(output[(row, col)].add(value.mul(previous[(source, col)])))?;
				}
			}
		}
		Ok(())
	}
}

// Intrinsic positive controls occupy the low bits before the target.
// Derive their complete local matrices here, independently of the registry.
pub(super) fn gate(
	kind: GateKind,
	[theta, phi, lambda]: [f64; 3],
	policy: NumericalPolicy,
) -> Result<Matrix> {
	use GateKind as G;
	let phase = |x| C::from_polar(1., x);
	let h = C::from(std::f64::consts::FRAC_1_SQRT_2);
	let zero = C::default();
	let one = C::from(1.);
	let i = C::i();
	let sqrt_x = C::new(0.5, 0.5);
	let half = theta.mul(0.5);
	let (sin, cos) = half.sin_cos();
	let [aa, ab, ba, bb] = match kind {
		G::GlobalPhase => return matrix::allocate(1, 1, policy, |_, _| phase(theta)),
		G::Swap => {
			return matrix::allocate(4, 4, policy, |row, col| {
				C::from(f64::from(row == (col >> 1 | (col & 1) << 1)))
			});
		}
		G::Id => [one, zero, zero, one],
		G::H => [h, h, h, h.neg()],
		G::X | G::Cx | G::Ccx => [zero, one, one, zero],
		G::Y | G::Cy => [zero, i.neg(), i, zero],
		G::Z | G::Cz => [one, zero, zero, one.neg()],
		G::S => [one, zero, zero, i],
		G::Sdg => [one, zero, zero, i.neg()],
		G::T => [one, zero, zero, h.add(i.mul(h))],
		G::Tdg => [one, zero, zero, h.add(i.neg().mul(h))],
		G::Sx => [sqrt_x, sqrt_x.conj(), sqrt_x.conj(), sqrt_x],
		G::Sxdg => [sqrt_x.conj(), sqrt_x, sqrt_x, sqrt_x.conj()],
		G::Phase => [one, zero, zero, phase(theta)],
		G::Rx => [C::from(cos), i.mul(-sin), i.mul(-sin), C::from(cos)],
		G::Ry => [C::from(cos), C::from(-sin), C::from(sin), C::from(cos)],
		G::Rz => [phase(-half), zero, zero, phase(half)],
		// OpenQASM 3.1 includes exp(i theta/2). Keep the factors separate
		// so a finite pair of large angles never overflows in addition.
		G::U => [
			C::from(cos),
			phase(lambda).mul(-sin),
			phase(phi).mul(sin),
			phase(phi).mul(phase(lambda)).mul(cos),
		]
		.map(|value| value.mul(phase(half))),
	};
	let (controls, width) = match kind {
		G::Cx | G::Cy | G::Cz => (1, 4),
		G::Ccx => (3, 8),
		_ => (0, 2),
	};
	matrix::allocate(width, width, policy, |r, col| {
		if r & col & controls != controls {
			return C::from(f64::from(r == col));
		}
		match (r == controls, col == controls) {
			(true, true) => aa,
			(true, false) => ab,
			(false, true) => ba,
			_ => bb,
		}
	})
}

pub(super) const fn finite(entry: C) -> Result<C> {
	if entry.re.is_finite() && entry.im.is_finite() {
		Ok(entry)
	} else {
		Err(Error::NonFinite)
	}
}

// Square a local action without extra factorization or packing scratch.
fn product(left: &Matrix, right: &Matrix, policy: NumericalPolicy) -> Result<Matrix> {
	let mut result = matrix::allocate(left.nrows(), right.ncols(), policy, |_, _| C::default())?;
	for col in 0..right.ncols() {
		for row in 0..left.nrows() {
			let value = (0..left.ncols()).fold(C::default(), |sum, index| {
				sum.add(left[(row, index)].mul(right[(index, col)]))
			});
			result[(row, col)] = finite(value)?;
		}
	}
	Ok(result)
}

// Each written power costs one evaluation of its operands. Square a local
// matrix at most once per bit, independent of the number of active paths.
pub(super) fn power(
	mut base: Matrix,
	adjoint: bool,
	count: usize,
	policy: NumericalPolicy,
) -> Result<Matrix> {
	if count == 0 {
		return matrix::allocate(base.nrows(), base.ncols(), policy, |r, col| {
			C::from(f64::from(r == col))
		});
	}
	if adjoint {
		base = matrix::snapshot(base.adjoint(), policy)?;
	}
	if count == 1 {
		return Ok(base);
	}
	let mut value = matrix::snapshot(base.as_ref(), policy)?;
	for shift in (0..count.ilog2()).rev() {
		value = product(&value, &value, policy)?;
		if count >> shift & 1 != 0 {
			value = product(&value, &base, policy)?;
		}
	}
	Ok(value)
}
