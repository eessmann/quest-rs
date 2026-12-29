//! Finite programs used in native execution and admission tests.
use super::*;
use quest_compile::{NativeSynthesis, prelude::*};

pub(super) fn programs() -> Result<Cases> {
	let mut cases = matrices()?;
	cases.extend(controls()?);
	cases.extend(channels()?);
	let mut b = Region::new(20, 0)?;
	b.gate(Gate::X, &[b.qubit(0)?], &[])?;
	cases.push(("sampling-budget", direct(b)?));
	let mut b = Region::new(1, 1)?;
	b.gate(Gate::X, &[b.qubit(0)?], &[])?;
	b.measure(b.qubit(0)?, b.bit(0)?)?;
	cases.push(("shot", direct(b)?));
	let mut b = Region::new(2, 2)?;
	let first = b.measure(b.qubit(1)?, b.bit(1)?)?;
	b.measure(b.qubit(0)?, b.bit(0)?)?;
	let phase = b.global_phase(Angle::pi(1, 2)?, &[])?;
	b.depend(phase, first)?;
	cases.push(("sampling-order", direct(b)?));

	let large = Angle::rational_pi(quest_compile::RBig::from_parts_signed(
		format!("1{}1", "0".repeat(398)).parse()?,
		format!("1{}", "0".repeat(399)).parse()?,
	))?;
	for angle in [Angle::pi(1, 1)?, large] {
		let mut b = Region::new(1, 0)?;
		b.gate(Gate::Rz(angle), &[b.qubit(0)?], &[])?;
		cases.push(("exact-storage", direct(b)?));
	}

	let mut b = Region::new(2, 1)?;
	b.gate(Gate::Id, &[b.qubit(0)?], &[])?;
	b.gate(Gate::Rz(Angle::pi(1, 2)?), &[b.qubit(0)?], &[])?;
	b.measure(b.qubit(1)?, b.bit(0)?)?;
	let (sparse, _) = b.finish()?.optimize_exact()?;
	let (region, _) = sparse.synthesize_rotations(
		&NativeSynthesis::default(),
		0.1,
		23,
		quest_compile::certified::Limits::default(),
	)?;
	cases.push(("sparse-measure", Program::from_region(region, &[])?));
	Ok(cases)
}

fn controls() -> Result<Cases> {
	let mut cases = Vec::new();
	for (theta, target) in [(0.1, Some(1)), (-0.7, Some(2)), (0.1, None)] {
		let mut b = Region::new(3, 0)?;
		let (a, t) = (b.qubit(0)?, b.qubit(1)?);
		b.gate(Gate::H, &[a], &[])?;
		let negative = [Control::new(a, Zero)];
		b.global_phase(Angle::pi(1, 4)?, &negative)?;
		b.gate(
			Gate::Rz(Angle::radians(0.25)?),
			&[t],
			&[Control::new(a, One)],
		)?;
		b.gate(Gate::Rx(Angle::radians(theta)?), &[t], &[])?;
		if let Some(i) = target {
			b.gate(Gate::Rx(Angle::radians(-theta)?), &[b.qubit(i)?], &negative)?;
		}
		cases.push(("finite-rotation", direct(b)?));
	}
	let mut b = Region::new(2, 0)?;
	for gate in [Gate::Rz(Angle::pi(2, 1)?), Gate::Sx] {
		b.gate(gate, &[b.qubit(1)?], &[Control::new(b.qubit(0)?, One)])?;
	}
	cases.push(("controlled-phase", direct(b)?));
	for inverse in [false, true] {
		for polarity in [None, Some(Zero), Some(One)] {
			let mut b = Region::new(3, 0)?;
			let controls = match polarity {
				None => Vec::new(),
				Some(sign) => vec![
					Control::new(b.qubit(2)?, sign),
					Control::new(b.qubit(0)?, Zero),
				],
			};
			let gate = Gate::U {
				theta: Angle::pi(1, 2)?,
				phi: Angle::pi(0, 1)?,
				lambda: Angle::pi(1, 1)?,
			};
			b.gate(
				if inverse { gate.adjoint()? } else { gate },
				&[b.qubit(1)?],
				&controls,
			)?;
			b.gate(Gate::H, &[b.qubit(1)?], &controls)?;
			cases.push(("controlled-u", direct(b)?));
		}
	}
	Ok(cases)
}

fn channels() -> Result<Cases> {
	let mut cases = Vec::new();
	let mut b = ProgramBuilder::new()?;
	let q = b.qubit("q", 1)?;
	let target = b.index(&q, &b.integer::<64>(0)?)?;
	b.channel(
		vec![op(Mat::identity(2, 2))?],
		&[target],
		1e-12,
		MatrixPolicy::default(),
	)?;
	cases.push(("identity-channel", b.finish()?));

	// The second use sees the control cleared by the first reset.
	let mut region = Region::new(2, 0)?;
	let target = [region.qubit(0)?];
	let control = region.qubit(1)?;
	region.numerical(phased_flip()?, &target, &[Control::new(control, One)])?;
	region.channel(vec![phased_flip()?], &target, 0.0)?;
	region.reset(control)?;
	let bound = region.finish()?.bind(&[])?;
	let mut b = ProgramBuilder::new()?;
	let a = b.qubit("a", 1)?;
	let second = b.qubit("b", 1)?;
	let shared = b.qubit("c", 1)?;
	b.region(bound.clone(), &[a, shared.clone()], &[])?;
	b.region(bound, &[second, shared], &[])?;
	cases.push(("profile-channel", b.finish()?));

	let mut b = Region::new(1, 0)?;
	let q = [b.qubit(0)?];
	let matrix = x()?;
	b.numerical(matrix.clone(), &q, &[])?;
	b.numerical(
		op(faer::mat![[C::ONE, C::ZERO], [C::ZERO, -C::ONE]])?,
		&q,
		&[],
	)?;
	b.channel(vec![matrix], &q, 1e-12)?;
	cases.push(("channel-lifetime", direct(b)?));

	let mut b = Region::new(1, 0)?;
	let q = [b.qubit(0)?];
	b.gate(Gate::X, &q, &[])?;
	let k0 = op(faer::mat![
		[C::ONE, C::ZERO],
		[C::ZERO, C::from(0.75_f64.sqrt())]
	])?;
	let k1 = op(faer::mat![[C::ZERO, C::from(0.5)], [C::ZERO, C::ZERO]])?;
	b.channel(vec![k0, k1], &q, 1e-12)?;
	cases.push(("damping", direct(b)?));
	let mut b = Region::new(1, 1)?;
	let (q, c) = (b.qubit(0)?, b.bit(0)?);
	b.reset(q)?;
	b.measure(q, c)?;
	b.gate_if(c, false, Gate::X, &[q], &[])?;
	cases.push(("reset-branch", direct(b)?));
	Ok(cases)
}

pub(super) fn zero_projections() -> Result<Cases> {
	let mut cases = Vec::new();
	for reset in [false, true] {
		let mut b = Region::new(1, 1)?;
		let (q, c) = (b.qubit(0)?, b.bit(0)?);
		b.measure(q, c)?;
		b.reset(q)?;
		b.numerical(op(Mat::zeros(2, 2))?, &[q], &[])?;
		if reset {
			b.reset(q)?;
		} else {
			b.measure(q, c)?;
		}
		cases.push(("zero-projection", direct(b)?));
	}
	Ok(cases)
}

fn matrices() -> Result<Cases> {
	let mut cases = Vec::new();
	let value = |i| u32::try_from(i).map_or(f64::NAN, f64::from);
	let matrix = Mat::from_fn(4, 4, |r, c| {
		C::new(
			(2.0_f64.mul_add(value(c), 1. + value(r))) / 10.,
			(value(r) - value(c)) / 7.,
		)
	});
	let mut b = Region::new(3, 0)?;
	b.numerical(op(matrix)?, &[b.qubit(2)?, b.qubit(0)?], &[])?;
	cases.push(("nonsorted", direct(b)?));
	let mut b = Region::new(2, 0)?;
	let matrix = faer::mat![
		[C::new(0.2, 0.3), C::new(0.5, -0.7)],
		[C::new(-0.1, 0.4), C::new(0.9, 0.2)]
	];
	b.numerical(
		op(matrix)?,
		&[b.qubit(1)?],
		&[Control::new(b.qubit(0)?, Zero)],
	)?;
	cases.push(("signed-density", direct(b)?));
	let mut b = Region::new(1, 0)?;
	b.numerical(op(faer::mat![[C::new(0.25, -0.5)]])?, &[], &[])?;
	cases.push(("scalar", direct(b)?));

	for (id, phase, order) in [
		("dense-budget", C::ONE, [0, 1, 2, 3, 4]),
		("diagonal-budget", C::I, [4, 3, 2, 1, 0]),
	] {
		let mut b = Region::new(5, 0)?;
		let targets = order
			.map(|i| b.qubit(i))
			.into_iter()
			.collect::<std::result::Result<Vec<_>, _>>()?;
		b.numerical(
			op(Mat::from_fn(
				32,
				32,
				|r, c| if r == c { phase } else { C::ZERO },
			))?,
			&targets,
			&[],
		)?;
		cases.push((id, direct(b)?));
	}

	let mut b = Region::new(4, 0)?;
	let diagonal = [C::from(2.), C::I, C::from(-0.5), C::new(1., 1.)];
	let matrix = op(Mat::from_fn(4, 4, |r, c| {
		if r == c { diagonal[r] } else { C::ZERO }
	}))?;
	for [a, t, c, d] in [[2, 0, 1, 3], [0, 2, 3, 1]] {
		b.numerical(
			matrix.clone(),
			&[b.qubit(a)?, b.qubit(t)?],
			&[
				Control::new(b.qubit(c)?, Zero),
				Control::new(b.qubit(d)?, One),
			],
		)?;
	}
	cases.push(("diagonal", direct(b)?));
	let mut b = Region::new(6, 0)?;
	b.gate(Gate::H, &[b.qubit(0)?], &[])?;
	cases.push(("existing-owner", direct(b)?));
	Ok(cases)
}

pub(super) fn swap_profiles() -> Result<Cases> {
	let mut cases = Vec::new();
	for admit in [false, true] {
		let mut b = Region::new(6, 0)?;
		let matrix = op(Mat::from_fn(32, 32, |r, c| {
			C::from(f64::from(
				r == match c {
					0 => 1,
					1 => 0,
					_ => c,
				},
			))
		}))?;
		let targets = (0..5)
			.map(|i| b.qubit(i))
			.collect::<std::result::Result<Vec<_>, _>>()?;
		for sign in [Zero, One] {
			let matrix = if admit {
				matrix
					.clone()
					.admit_unitary(1e-12, MatrixPolicy::default(), 70_000)?
			} else {
				matrix.clone()
			};
			b.numerical(matrix, &targets, &[Control::new(b.qubit(5)?, sign)])?;
		}
		cases.push(("swap-profiles", direct(b)?));
	}
	Ok(cases)
}
