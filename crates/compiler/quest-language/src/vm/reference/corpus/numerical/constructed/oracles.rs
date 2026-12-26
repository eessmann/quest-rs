use super::*;
use quest_compile::Operation;

pub(super) fn programs() -> Result<Cases> {
	let mut cases = profiles()?;
	let mut leaf = Region::new(2, 0)?;
	leaf.numerical(phased_flip()?, &[leaf.qubit(0)?], &[])?;
	leaf.gate(Gate::H, &[leaf.qubit(1)?], &[])?;
	leaf.global_phase(Angle::radians(0.37)?, &[])?;
	let fragment = freeze(leaf)?;
	for retained in [true, false] {
		let mut b = Region::new(3, 0)?;
		for (adjoint, [a, t], sign) in [
			(false, [2, 0], Zero),
			(true, [0, 2], One),
			(false, [0, 2], Zero),
		] {
			let body = if adjoint {
				fragment.adjoint()
			} else {
				fragment.clone()
			};
			let targets = [b.qubit(a)?, b.qubit(t)?];
			let controls = [Control::new(b.qubit(1)?, sign)];
			if retained {
				b.oracle(&body, &targets, &controls)?;
				continue;
			}
			for operation in body.decompose(&targets, &controls, MatrixPolicy::default())? {
				match operation {
					Operation::Numerical {
						matrix,
						targets,
						controls,
					} => {
						b.numerical(matrix, &targets, &controls)?;
					}
					Operation::Gate {
						gate: BoundGate::H,
						targets,
						controls,
					} => {
						b.gate(Gate::H, &targets, &controls)?;
					}
					Operation::GlobalPhase { radians, controls } => {
						b.global_phase(Angle::radians(radians)?, &controls)?;
					}
					_ => return Err(std::io::Error::other("unexpected oracle operation").into()),
				}
			}
		}
		cases.push(("expanded", direct(b)?));
	}
	let mut b = Region::new(8, 0)?;
	let controls = (0..6)
		.map(|i| b.qubit(i).map(|q| Control::new(q, One)))
		.collect::<std::result::Result<Vec<_>, _>>()?;
	b.oracle(&fragment, &[b.qubit(7)?, b.qubit(6)?], &controls)?;
	cases.push(("oracle-budget", direct(b)?));
	let mut b = Region::new(2, 0)?;
	b.oracle(&fragment, &[b.qubit(0)?, b.qubit(1)?], &[])?;
	cases.push(("snapshot", direct(b)?));
	let mut middle = Region::new(2, 0)?;
	middle.oracle(&fragment, &[middle.qubit(1)?, middle.qubit(0)?], &[])?;
	let nested = freeze(middle)?;
	let mut b = Region::new(3, 0)?;
	for body in [nested.clone(), nested.adjoint()] {
		b.oracle(
			&body,
			&[b.qubit(2)?, b.qubit(0)?],
			&[Control::new(b.qubit(1)?, Zero)],
		)?;
	}
	cases.push(("nested", direct(b)?));

	let mut b = Region::new(2, 0)?;
	let matrix = x()?;
	let target = [b.qubit(1)?];
	let negative = [Control::new(b.qubit(0)?, Zero)];
	b.numerical(matrix.clone(), &target, &negative)?;
	b.oracle(&matrix_body(matrix.clone())?, &target, &negative)?;
	b.numerical(matrix, &target, &[Control::new(b.qubit(0)?, One)])?;
	cases.push(("matching-profile", direct(b)?));
	Ok(cases)
}

fn matrix_body(matrix: NumericalOperator) -> Result<OracleFragment> {
	let mut leaf = Region::new(1, 0)?;
	leaf.numerical(matrix, &[leaf.qubit(0)?], &[])?;
	freeze(leaf)
}

fn operator(scale: f64, tolerance: Option<f64>) -> Result<NumericalOperator> {
	let matrix = op(faer::mat![
		[C::ZERO, C::new(0., scale)],
		[C::from(scale), C::ZERO]
	])?;
	Ok(if let Some(tol) = tolerance {
		matrix.admit_unitary(tol, MatrixPolicy::default(), 64)?
	} else {
		matrix
	})
}

fn profiles() -> Result<Cases> {
	let mut cases = Vec::new();
	for (controlled, inverse, tolerance) in [
		(true, false, None),
		(true, true, None),
		(true, false, Some(1e-12)),
		(true, true, Some(1e-12)),
		(false, false, None),
		(false, false, Some(1e-12)),
		(false, false, Some(1e-10)),
	] {
		let mut b = Region::new(4, 0)?;
		let controls = if controlled {
			vec![
				Control::new(b.qubit(0)?, Zero),
				Control::new(b.qubit(1)?, One),
				Control::new(b.qubit(2)?, One),
			]
		} else {
			vec![]
		};
		let matrix = operator(1., tolerance)?;
		if inverse {
			b.oracle(&matrix_body(matrix)?.adjoint(), &[b.qubit(3)?], &controls)?;
		} else {
			b.numerical(matrix, &[b.qubit(3)?], &controls)?;
		}
		cases.push(("evidence", direct(b)?));
	}
	for split in [false, true] {
		let mut b = Region::new(4, 0)?;
		let first = operator(1., Some(1e-12))?;
		let second = if split {
			operator(1., Some(1e-12))?
		} else {
			first.clone()
		};
		b.numerical(first, &[b.qubit(3)?], &[Control::new(b.qubit(0)?, Zero)])?;
		b.oracle(
			&matrix_body(second)?.adjoint(),
			&[b.qubit(3)?],
			&[Control::new(b.qubit(0)?, One)],
		)?;
		cases.push(("split", direct(b)?));
	}
	for tolerance in [None, Some(1e-3)] {
		let mut b = Region::new(2, 0)?;
		b.numerical(
			operator(1.000_001, tolerance)?,
			&[b.qubit(0)?],
			&[Control::new(b.qubit(1)?, Zero)],
		)?;
		cases.push(("loose", direct(b)?));
	}
	for (scale, tolerance, nested) in [
		(1., Some(1e-3), false),
		(1., Some(1e-3), true),
		(1.3, None, false),
	] {
		let matrix = operator(scale, tolerance)?;
		let mut b = Region::new(5, 0)?;
		b.numerical(matrix.clone(), &[b.qubit(1)?], &[])?;
		let body = if nested {
			let mut mid = Region::new(2, 0)?;
			mid.oracle(
				&matrix_body(matrix.clone())?,
				&[mid.qubit(0)?],
				&[Control::new(mid.qubit(1)?, One)],
			)?;
			Some(freeze(mid)?)
		} else {
			None
		};
		for (target, [(a, s), (c, t), (d, u)], adjoint) in [
			(2, [(0, Zero), (1, One), (3, One)], false),
			(4, [(2, One), (3, Zero), (0, One)], true),
			(2, [(0, Zero), (1, One), (3, One)], false),
		] {
			let (a, c, d) = (
				Control::new(b.qubit(a)?, s),
				Control::new(b.qubit(c)?, t),
				Control::new(b.qubit(d)?, u),
			);
			if let Some(body) = &body {
				b.oracle(
					&if adjoint {
						body.adjoint()
					} else {
						body.clone()
					},
					&[b.qubit(target)?, d.qubit()],
					&[a, c],
				)?;
			} else {
				b.numerical(matrix.clone(), &[b.qubit(target)?], &[a, c, d])?;
			}
		}
		cases.push(("dense-profile", direct(b)?));
	}
	Ok(cases)
}
