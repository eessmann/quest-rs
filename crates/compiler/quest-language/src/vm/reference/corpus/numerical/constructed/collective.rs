//! Programs prepared by collective tests, including each distinct rank input.
use super::*;

pub(super) fn programs() -> Result<Cases> {
	let mut cases = Vec::new();
	let mut b = Region::new(2, 0)?;
	let (a, t) = (b.qubit(0)?, b.qubit(1)?);
	b.gate(Gate::H, &[a], &[])?;
	let negative = [Control::new(a, Zero)];
	b.global_phase(Angle::pi(1, 4)?, &negative)?;
	b.gate(Gate::Rx(Angle::radians(-0.7)?), &[t], &negative)?;
	cases.push(("partition", direct(b)?));

	let mut b = Region::new(2, 0)?;
	b.gate(Gate::H, &[b.qubit(0)?], &[])?;
	b.gate(Gate::X, &[b.qubit(1)?], &[Control::new(b.qubit(0)?, One)])?;
	cases.push(("bell", direct(b)?));
	for (id, angle) in [
		("oracle-37", 0.37),
		("oracle-38", 0.38),
		("oracle-20", 0.2),
		("oracle-40", 0.4),
	] {
		let mut leaf = Region::new(1, 0)?;
		leaf.numerical(x()?, &[leaf.qubit(0)?], &[])?;
		leaf.global_phase(Angle::radians(angle)?, &[])?;
		let mut b = Region::new(2, 0)?;
		b.oracle(&freeze(leaf)?, &[b.qubit(1)?], &[])?;
		cases.push((id, direct(b)?));
	}
	let mut b = Region::new(2, 1)?;
	b.measure(b.qubit(0)?, b.bit(0)?)?;
	cases.push(("coherent-measure", direct(b)?));
	for case in 0..6 {
		for different in [false, true] {
			cases.push(("different", differing_semantics(case, different)?));
		}
	}
	for shared in [true, false] {
		let first = x()?;
		let second = if shared { first.clone() } else { x()? };
		let mut b = Region::new(2, 0)?;
		b.numerical(first, &[b.qubit(0)?], &[])?;
		b.numerical(second, &[b.qubit(1)?], &[])?;
		cases.push(("shared-matrix", direct(b)?));

		let first = single(Gate::H)?;
		let second = if shared {
			first.clone()
		} else {
			single(Gate::H)?
		};
		let mut b = Region::new(2, 0)?;
		b.oracle(&first, &[b.qubit(0)?], &[])?;
		b.oracle(&second, &[b.qubit(1)?], &[])?;
		cases.push(("shared-oracle", direct(b)?));
	}
	let mut leaf = Region::new(1, 0)?;
	leaf.global_phase(Angle::radians(0.25)?, &[])?;
	let mut b = Region::new(3, 0)?;
	let (a, t, c) = (b.qubit(0)?, b.qubit(1)?, b.qubit(2)?);
	let negative = [Control::new(c, Zero)];
	b.global_phase(Angle::radians(0.25)?, &negative)?;
	b.gate(Gate::X, &[a], &[])?;
	b.gate(Gate::X, &[t], &[Control::new(a, One)])?;
	b.oracle(&freeze(leaf)?.adjoint(), &[t], &negative)?;
	let matrix = x()?.admit_unitary(1e-12, MatrixPolicy::default(), 64)?;
	for sign in [One, Zero] {
		b.numerical(matrix.clone(), &[t], &[Control::new(a, sign)])?;
	}
	cases.push(("recipe", direct(b)?));
	Ok(cases)
}

fn differing_semantics(case: usize, different: bool) -> Result<Built> {
	let mut p = Region::new(3, 0)?;
	let a = p.qubit(0)?;
	let b = p.qubit(1)?;
	let c = p.qubit(2)?;
	match case {
		0 => {
			let sign = if different { -1. } else { 1. };
			let matrix =
				faer::Mat::from_fn(2, 2, |r, col| C::new(0., if r == col { sign } else { 0. }));
			p.numerical(
				NumericalOperator::from_view(&matrix, MatrixPolicy::default())?,
				&[a],
				&[],
			)?;
		}
		1 => {
			p.gate(
				Gate::X,
				&[a],
				&[Control::new(b, if different { Zero } else { One })],
			)?;
		}
		2 => {
			let targets = if different { [a, b] } else { [b, a] };
			p.gate(Gate::Swap, &targets, &[])?;
		}
		3 => {
			p.global_phase(
				Angle::radians(if different { 0.4 } else { 0.3 })?,
				&[Control::new(c, Zero)],
			)?;
		}
		4 => {
			let mut body = Region::new(1, 0)?;
			body.gate(Gate::S, &[body.qubit(0)?], &[])?;
			let inner = OracleFragment::builder(body.finish()?.bind(&[])?)
				.matrix_tolerance(1e-12)?
				.build()?;
			let mut outer = Region::new(1, 0)?;
			outer.oracle(&inner, &[outer.qubit(0)?], &[])?;
			let outer = OracleFragment::builder(outer.finish()?.bind(&[])?)
				.matrix_tolerance(1e-12)?
				.build()?;
			p.oracle(&if different { outer.adjoint() } else { outer }, &[a], &[])?;
		}
		_ => {
			p.gate(
				Gate::Rz(Angle::radians(if different { 0.1 } else { 0.2 })?),
				&[a],
				&[],
			)?;
		}
	}
	direct(p)
}
