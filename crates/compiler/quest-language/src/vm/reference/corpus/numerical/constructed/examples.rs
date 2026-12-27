use super::*;

pub(super) fn programs() -> Result<Cases> {
	let mut cases = Vec::new();
	let mut b = Region::new(1, 0)?;
	let q = [b.qubit(0)?];
	let theta = b.parameter("theta")?;
	b.gate(Gate::H, &q, &[])?;
	b.gate(Gate::Rz(Angle::parameter(theta)?), &q, &[])?;
	b.numerical(
		x()?.admit_unitary(1e-12, MatrixPolicy::default(), 64)?,
		&q,
		&[],
	)?;
	let template = b.finish()?;
	for angle in [0.25, -0.5] {
		cases.push((
			"prepared-reuse",
			Program::from_region(template.clone(), &[(theta, angle)])?,
		));
	}
	for distinct in [false, true] {
		let mut b = Region::new(3, 0)?;
		for i in 1..=64 {
			let value = if distinct {
				f64::from(i) / 1024.
			} else {
				0.03125
			};
			b.gate(Gate::Ry(Angle::radians(value)?), &[b.qubit(2)?], &[])?;
		}
		cases.push(("repeated-rotations", direct(b)?));
	}
	let mut b = Region::new(3, 0)?;
	let theta = b.parameter("theta")?;
	for _ in 0..32 {
		for angle in [Angle::radians(0.03125)?, Angle::parameter(theta)?] {
			b.gate(Gate::Ry(angle), &[b.qubit(2)?], &[])?;
		}
	}
	let template = b.finish()?;
	for angle in [0.0625, -0.0625] {
		cases.push((
			"changed-binding",
			Program::from_region(template.clone(), &[(theta, angle)])?,
		));
	}
	for shared in [false, true] {
		let operator = || -> Result<_> {
			Ok(phased_flip()?.admit_unitary(1e-12, MatrixPolicy::default(), 64)?)
		};
		let first: NumericalOperator = operator()?;
		let second = if shared { first.clone() } else { operator()? };
		let mut b = Region::new(3, 0)?;
		b.numerical(first, &[b.qubit(2)?], &[Control::new(b.qubit(0)?, Zero)])?;
		b.numerical(second, &[b.qubit(1)?], &[Control::new(b.qubit(0)?, One)])?;
		cases.push(("signed-matrices", direct(b)?));
	}
	let mut leaf = Region::new(1, 0)?;
	leaf.gate(Gate::Rz(Angle::radians(0.375)?), &[leaf.qubit(0)?], &[])?;
	leaf.global_phase(Angle::radians(0.125)?, &[])?;
	let mut middle = Region::new(2, 0)?;
	middle.oracle(
		&freeze(leaf)?,
		&[middle.qubit(0)?],
		&[Control::new(middle.qubit(1)?, One)],
	)?;
	let body = freeze(middle)?;
	let mut b = Region::new(3, 0)?;
	for (sign, fragment) in [(Zero, body.clone()), (One, body.adjoint())] {
		b.oracle(
			&fragment,
			&[b.qubit(2)?, b.qubit(1)?],
			&[Control::new(b.qubit(0)?, sign)],
		)?;
	}
	cases.push(("nested-reuse", direct(b)?));
	Ok(cases)
}
