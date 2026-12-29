use super::*;
use quest_compile::{BeamOptions, NativeSynthesis, PortableOptimizer, PortableOptions, prelude::*};

pub(super) fn programs() -> Result<Cases> {
	let mut cases = scores()?;
	for (channel, count) in [(true, 2), (false, 2), (false, 4)] {
		let mut b = ProgramBuilder::new()?;
		let q = [b.qubit("q", 1)?];
		let policy = MatrixPolicy::default();
		for _ in 0..count {
			if channel {
				b.channel(vec![op(Mat::identity(1, 1))?], &[], -0.0, policy)?;
			} else {
				b.matrix(BoundGate::X.matrix(policy)?, &q, &[])?;
			}
		}
		cases.push(("independent-matrices", b.finish()?));
	}
	cases.extend(artifacts()?);
	cases.extend(channel_artifacts()?);
	cases.extend(sweep()?);

	for (name, gates) in [
		("hadamard", vec![Gate::H]),
		("hadamard-pair", vec![Gate::H, Gate::H]),
		("seventh", vec![Gate::Rz(Angle::pi(1, 7)?)]),
		("zero-rotation", vec![Gate::Rz(Angle::pi(0, 1)?)]),
	] {
		let mut builder = Region::new(1, 0)?;
		for gate in gates {
			builder.gate(gate, &[builder.qubit(0)?], &[])?;
		}
		cases.push((name, direct(builder)?));
	}
	let mut builder = ProgramBuilder::new()?;
	let q = builder.qubit("q", 1)?;
	for _ in 0..16_385 {
		builder.gate(G::H, &[], std::slice::from_ref(&q))?;
	}
	cases.push(("worker-storage", builder.finish()?));

	let mut builder = ProgramBuilder::new()?;
	let q = builder.qubit("q", 1)?;
	let body = builder.oracle("oracle", single(Gate::H)?)?;
	let angle = builder.angle(Angle::pi(1, 8)?)?;
	builder.gate(G::Rz, &[angle], std::slice::from_ref(&q))?;
	builder.call_gate(&body, &[], &[q], &[])?;
	cases.push(("scalar-oracle", builder.finish()?));

	let mut builder = Region::new(2, 1)?;
	let (q, other, c) = (builder.qubit(0)?, builder.qubit(1)?, builder.bit(0)?);
	builder.gate(
		Gate::Rz(Angle::pi(1, 4)?),
		&[q],
		&[Control::new(other, Zero)],
	)?;
	builder.measure(q, c)?;
	builder.gate_if(c, true, Gate::X, &[other], &[])?;
	builder.reset(q)?;
	cases.push(("feedback", direct(builder)?));

	let mut finite = Region::new(1, 1)?;
	let (q, c) = (finite.qubit(0)?, finite.bit(0)?);
	finite.gate(Gate::Rz(Angle::pi(1, 4)?), &[q], &[])?;
	finite.measure(q, c)?;
	finite.gate_if(c, true, Gate::X, &[q], &[])?;
	let mut builder = ProgramBuilder::new()?;
	let wire = builder.qubit("q", 1)?;
	let zero = builder.bitstring::<1>("0")?;
	let result = builder.output("result", &zero)?;
	builder.region(finite.finish()?.bind(&[])?, &[wire], &[result])?;
	cases.push(("embedded-feedback", builder.finish()?));

	for channel in [false, true] {
		let mut builder = ProgramBuilder::new()?;
		let register = builder.qubit("q", 2)?;
		let target = [builder.index(&register, &builder.integer::<64>(0)?)?];
		builder.gate(G::H, &[], &target)?;
		let x = BoundGate::X.matrix(MatrixPolicy::default())?;
		if channel {
			builder.channel(vec![x], &target, 1e-12, MatrixPolicy::default())?;
		} else {
			builder.matrix(x, &target, &[])?;
		}
		cases.push(("payload", builder.finish()?));

		let mut builder = Region::new(1, 0)?;
		let q = [builder.qubit(0)?];
		builder.gate(Gate::Rz(Angle::radians(0.2)?), &q, &[])?;
		if channel {
			builder.channel(vec![op(Mat::identity(2, 2))?], &q, 1e-12)?;
		} else {
			builder.numerical(
				op(Mat::from_fn(2, 2, |register, c| {
					C::from(if register == c { 2. } else { 0. })
				}))?,
				&q,
				&[],
			)?;
		}
		cases.push(("worker-payload", direct(builder)?));
	}
	cases.push(("gate-inventory", inventory()?));
	Ok(cases)
}

pub(super) fn sparse_register() -> Result<Cases> {
	let mut builder = ProgramBuilder::new()?;
	let register = builder.qubit("q", 1_000_000)?;
	let a = builder.index(&register, &builder.integer::<64>(1)?)?;
	let last = builder.index(&register, &builder.integer::<64>(999_999)?)?;
	builder.gate(G::T, &[], std::slice::from_ref(&last))?;
	builder.gate(G::T, &[], std::slice::from_ref(&a))?;
	let condition = builder.boolean(true)?;
	builder.if_else(&condition, |_| Ok(()), |_| Ok(()))?;
	builder.gate(G::Cx, &[], &[a.clone(), last])?;
	builder.gate(G::Tdg, &[], &[a])?;
	Ok(vec![("sparse-register", builder.finish()?)])
}

fn scores() -> Result<Cases> {
	let mut cases = Vec::new();

	let mut builder = ProgramBuilder::new()?;
	let a = builder.qubit("a", 1)?;
	let last = [builder.qubit("b", 1)?];
	let x = BoundGate::X.matrix(MatrixPolicy::default())?;
	builder.gate(G::T, &[], std::slice::from_ref(&a))?;
	builder.matrix(x.clone(), &last, &[(a, false)])?;
	builder.channel(vec![x], &last, 1e-12, MatrixPolicy::default())?;
	builder.gate(G::Tdg, &[], &last)?;
	cases.push(("signed-channel", builder.finish()?));

	let mut finite = Region::new(2, 1)?;
	finite.measure(finite.qubit(0)?, finite.bit(0)?)?;
	finite.measure(finite.qubit(1)?, finite.bit(0)?)?;
	let region = finite.finish()?;
	cases.push(("bit-overwrite", Program::from_region(region.clone(), &[])?));
	let mut builder = ProgramBuilder::new()?;
	let wires = [builder.qubit("a", 1)?, builder.qubit("b", 1)?];
	let zero = builder.bitstring::<1>("0")?;
	let bit = builder.local("result", &zero)?;
	builder.region(region.bind(&[])?, &wires, &[bit])?;
	cases.push(("embedded-overwrite", builder.finish()?));

	for (id, ordered, inverse_pair) in [
		("serial-t", Some(false), false),
		("reverse-t", Some(true), false),
		("parallel-t", None, false),
		("rewrite-t", Some(false), true),
	] {
		let mut finite = Region::new(2, 0)?;
		if inverse_pair {
			for _ in 0..2 {
				finite.gate(Gate::H, &[finite.qubit(0)?], &[])?;
			}
		}
		let first = finite.gate(Gate::T, &[finite.qubit(0)?], &[])?;
		let second = finite.gate(Gate::T, &[finite.qubit(1)?], &[])?;
		match ordered {
			Some(true) => finite.depend(second, first)?,
			Some(false) => finite.depend(first, second)?,
			None => {}
		}
		let bound = finite.finish()?.bind(&[])?;
		if ordered.is_some() {
			cases.push((id, Program::from_bound_region(bound.clone())?));
		}
		if !inverse_pair {
			let mut builder = ProgramBuilder::new()?;
			let wires = [builder.qubit("a", 1)?, builder.qubit("b", 1)?];
			builder.region(bound, &wires, &[])?;
			cases.push((id, builder.finish()?));
		}
	}
	let mut finite = Region::new(2, 0)?;
	finite.global_phase(
		Angle::pi(1, 4)?,
		&[
			Control::new(finite.qubit(0)?, One),
			Control::new(finite.qubit(1)?, Zero),
		],
	)?;
	cases.push(("multi-phase", direct(finite)?));
	Ok(cases)
}

fn channel_artifacts() -> Result<Cases> {
	let policy = MatrixPolicy::default();
	let near = op(Mat::from_fn(2, 2, |r, c| {
		C::from(if r == c { 0.99 } else { 0.0 })
	}))?;
	let mut finite = Region::new(1, 0)?;
	finite.channel(vec![near.clone()], &[finite.qubit(0)?], 0.1)?;
	let region = finite.finish()?;
	let mut embedded = ProgramBuilder::new()?;
	let q = embedded.qubit("q", 1)?;
	embedded.region(region.clone().bind(&[])?, &[q], &[])?;
	let mut structured = ProgramBuilder::new()?;
	let q = structured.qubit("q", 1)?;
	structured.channel(vec![near], &[q], 0.1, policy)?;

	let mut scalar = ProgramBuilder::new()?;
	scalar.qubit("q", 1)?;
	let identity = op(Mat::identity(1, 1))?;
	scalar.channel(vec![identity.clone()], &[], -0.0, policy)?;
	scalar.channel(vec![identity], &[], -0.0, policy)?;
	Ok(vec![
		("channel-tolerance", Program::from_region(region, &[])?),
		("channel-tolerance", embedded.finish()?),
		("channel-tolerance", structured.finish()?),
		("scalar-channels", scalar.finish()?),
	])
}

fn synthesized_artifacts() -> Result<Cases> {
	let mut cases = Vec::new();
	let mut combined = ProgramBuilder::new()?;
	let wire = [combined.qubit("q", 1)?];
	for (id, count, hadamard, controlled) in [
		("synth-zero", 0, false, false),
		("synth-leaf", 1, true, false),
		("synth-control", 1, false, true),
		("synth-two", 2, false, false),
		("synth-three", 3, false, false),
	] {
		let mut b = Region::new(if controlled { 2 } else { 1 }, 0)?;
		let q = [b.qubit(usize::from(controlled))?];
		let control = controlled.then_some(Control::new(b.qubit(0)?, Zero));
		if count == 0 {
			b.gate(Gate::Rz(Angle::pi(0, 1)?), &q, &[])?;
		}
		for _ in 0..count {
			b.gate(Gate::Rz(Angle::pi(1, 2)?), &q, control.as_slice())?;
		}
		if hadamard {
			b.gate(Gate::H, &q, &[])?;
		}
		let (f, _) = b.finish()?.synthesize_rotations(
			&NativeSynthesis::default(),
			0.1,
			23,
			quest_compile::certified::Limits::default(),
		)?;
		if matches!(id, "synth-zero" | "synth-leaf") {
			combined.region(f.clone().bind(&[])?, &wire, &[])?;
		}
		cases.push((id, Program::from_region(f, &[])?));
	}
	cases.push(("embedded-rotation", combined.finish()?));
	Ok(cases)
}

fn artifacts() -> Result<Cases> {
	let mut cases = Vec::new();
	for (name, denominator) in [("exact-quarter", 4), ("exact-half", 2)] {
		let mut b = ProgramBuilder::new()?;
		let q = [b.qubit("q", 1)?];
		let angle = b.angle(Angle::pi(1, denominator)?)?;
		b.gate(G::Rz, &[angle], &q)?;
		cases.push((name, b.finish()?));
	}
	for channel in [false, true] {
		let mut b = ProgramBuilder::new()?;
		let q = [b.qubit("q", 1)?];
		let x = BoundGate::X.matrix(MatrixPolicy::default())?;
		b.matrix(x.clone(), &q, &[])?;
		if channel {
			b.channel(vec![x], &q, 1e-10, MatrixPolicy::default())?;
			let oracle = b.oracle("oracle", single(Gate::H)?)?;
			b.call_gate(&oracle, &[], &q, &[])?;
			cases.push(("matrix-channel-oracle", b.finish()?));
		} else {
			b.matrix(x, &q, &[])?;
			cases.push(("matrix-pair", b.finish()?));
		}
	}
	cases.extend(synthesized_artifacts()?);
	let mut b = Region::new(1, 0)?;
	b.global_phase(Angle::pi(1, 2)?, &[])?;
	b.gate(Gate::Z, &[b.qubit(0)?], &[])?;
	let merged = b.finish()?;
	let adjoint = merged.clone().into_unitary()?.adjoint()?.into_program();
	for f in [merged, adjoint] {
		cases.push(("merged-phase", Program::from_region(f, &[])?));
	}

	let mut b = Region::new(2, 0)?;
	let theta = b.parameter("theta")?;
	let unused = b.parameter("unused")?;
	for gate in [
		Gate::Id,
		Gate::Rz(Angle::parameter(theta)?),
		Gate::H,
		Gate::Id,
	] {
		b.gate(gate, &[b.qubit(1)?], &[])?;
	}
	let (f, _) = b.finish()?.optimize_exact()?;
	cases.push((
		"sparse-artifact",
		Program::from_region(f, &[(theta, 0.25), (unused, 0.5)])?,
	));
	let mut b = Region::new(1, 0)?;
	let theta = b.parameter("theta")?;
	b.gate(Gate::Rz(Angle::parameter(theta)?), &[b.qubit(0)?], &[])?;
	cases.push((
		"artifact-binding",
		Program::from_region(b.finish()?, &[(theta, 0.25)])?,
	));
	let mut b = Region::new(1, 0)?;
	let theta = b.parameter("theta")?;
	let unused = b.parameter("unused")?;
	for gate in [Gate::H, Gate::H, Gate::Rz(Angle::parameter(theta)?)] {
		b.gate(gate, &[b.qubit(0)?], &[])?;
	}
	let bound = b.finish()?.bind(&[(theta, 0.25), (unused, 1.5)])?;
	let optimized = PortableOptimizer::from_bound(bound, PortableOptions::default())?
		.search(BeamOptions::default())?;
	cases.push((
		"bound-rewrite",
		Program::from_bound_region(optimized.into_value())?,
	));
	Ok(cases)
}

fn sweep() -> Result<Cases> {
	let mut cases = Vec::new();
	for runtime in [false, true] {
		let mut b = Region::new(2, 0)?;
		let (q, t) = (b.qubit(0)?, b.qubit(1)?);
		let theta = b.parameter("theta")?;
		for gate in [Gate::H, Gate::H, Gate::X] {
			b.gate(gate, &[q], &[])?;
		}
		b.gate(
			Gate::Rz(Angle::parameter(theta)?),
			&[t],
			&[Control::new(q, One)],
		)?;
		if runtime {
			cases.push((
				"runtime-sweep",
				Program::from_bound_region(b.finish()?.bind(&[(theta, 0.37)])?)?,
			));
			continue;
		}
		for _ in 0..2 {
			b.gate(Gate::H, &[t], &[])?;
		}
		let original = b.finish()?;
		let optimized = original.clone().optimize_portable()?.into_value();
		for angle in [0., 0.25, 0.75, -1.1] {
			for region in [&original, &optimized] {
				cases.push((
					"rotation-sweep",
					Program::from_bound_region(region.clone().bind(&[(theta, angle)])?)?,
				));
			}
		}
		let (staged, _) = original.optimize_exact()?;
		cases.push((
			"rotation-sweep",
			Program::from_bound_region(staged.bind(&[(theta, 0.4)])?)?,
		));
	}
	Ok(cases)
}

fn inventory() -> Result<Built> {
	let mut builder = Region::new(3, 0)?;
	let q = builder.qubit(0)?;
	let c = builder.qubit(1)?;
	let t = builder.qubit(2)?;
	for gate in [
		Gate::Id,
		Gate::X,
		Gate::Y,
		Gate::Z,
		Gate::H,
		Gate::S,
		Gate::Sdg,
		Gate::T,
		Gate::Tdg,
		Gate::Sx,
		Gate::Sxdg,
		Gate::Rx(Angle::pi(1, 3)?),
		Gate::Ry(Angle::pi(-1, 5)?),
		Gate::Rz(Angle::pi(2, 1)?),
		Gate::Phase(Angle::pi(1, 7)?),
	] {
		builder.gate(gate, &[q], &[])?;
	}
	for gate in [Gate::X, Gate::Y, Gate::Z] {
		builder.gate(gate, &[q], &[Control::new(c, One)])?;
	}
	builder.gate(Gate::Swap, &[t, q], &[])?;
	builder.gate(Gate::X, &[q], &[Control::new(t, One), Control::new(c, One)])?;
	builder.gate(
		Gate::U {
			theta: Angle::pi(1, 3)?,
			phi: Angle::pi(1, 5)?,
			lambda: Angle::pi(1, 7)?,
		},
		&[q],
		&[],
	)?;
	direct(builder)
}
