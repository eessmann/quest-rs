use googletest::Result;
use googletest::prelude::*;
#[allow(unused_imports)]
use quest_compile::prelude::*;
use quest_compile::*;

#[gtest]
fn rejects_foreign_operands_without_consuming_an_occurrence() -> Result<()> {
	let mut a = QuantumRegionBuilder::new(2, 1)?;
	let b = QuantumRegionBuilder::new(2, 1)?;
	expect_true!(a.gate(Gate::X, &[b.qubit(0)?], &[]).is_err());
	let id = a.gate(Gate::X, &[a.qubit(0)?], &[])?;
	expect_eq!(id.index(), 0);
	Ok(())
}

#[gtest]
fn controlled_full_turn_rotation_keeps_relative_phase() -> Result<()> {
	let mut b = QuantumRegionBuilder::new(2, 0)?;
	let q0 = b.qubit(0)?;
	let q1 = b.qubit(1)?;
	b.gate(
		Gate::Rz(Angle::pi(2, 1)?),
		&[q1],
		&[Control::new(q0, ControlState::One)],
	)?;
	let (program, report) = b.finish()?.optimize_exact()?;
	expect_eq!(report.removed.len(), 0);
	let plan = program.bind(&[])?.plan()?;
	expect_eq!(plan.instructions().len(), 1);
	Ok(())
}

#[gtest]
fn stochastic_and_classical_hazards_preserve_order() -> Result<()> {
	let mut b = QuantumRegionBuilder::new(2, 1)?;
	let q0 = b.qubit(0)?;
	let q1 = b.qubit(1)?;
	let c = b.bit(0)?;
	let first = b.measure(q0, c)?;
	let second = b.measure(q1, c)?;
	let p = b.finish()?;
	expect_true!(p.has_dependency(first, second)?);
	expect_eq!(p.schedule(), &[first, second]);
	Ok(())
}

#[gtest]
fn missing_nonfinite_and_duplicate_bindings_are_rejected() -> Result<()> {
	let mut b = QuantumRegionBuilder::new(1, 0)?;
	let t = b.parameter("theta")?;
	b.gate(Gate::Rx(Angle::parameter(t)?), &[b.qubit(0)?], &[])?;
	let p = b.finish()?;
	expect_true!(p.clone().bind(&[]).is_err());
	expect_true!(p.clone().bind(&[(t, f64::INFINITY)]).is_err());
	expect_true!(p.clone().bind(&[(t, 1.0), (t, 2.0)]).is_err());
	expect_eq!(p.bind(&[(t, 0.5)])?.plan()?.instructions().len(), 1);
	Ok(())
}

#[gtest]
fn exact_cancellation_stops_at_measurement() -> Result<()> {
	let mut b = QuantumRegionBuilder::new(1, 1)?;
	let q = b.qubit(0)?;
	b.gate(Gate::X, &[q], &[])?;
	b.measure(q, b.bit(0)?)?;
	b.gate(Gate::X, &[q], &[])?;
	let (p, r) = b.finish()?.optimize_exact()?;
	expect_eq!(p.schedule().len(), 3);
	expect_eq!(r.removed.len(), 0);
	expect_true!(p.into_unitary().is_err());
	Ok(())
}

#[gtest]
fn arbitrary_rational_angles_validate_and_normalize_raw_ratios() -> Result<()> {
	use quest_compile::RBig;
	for numerator in [0, 1] {
		expect_true!(matches!(
			Angle::pi(numerator, 0),
			Err(quest_compile::language::angle::Error::ZeroDenominator)
		));
	}
	expect_eq!(
		Angle::rational_pi(RBig::from_parts_signed(2.into(), (-4).into()))?,
		Angle::pi(-1, 2)?
	);
	Ok(())
}

#[gtest]
fn channel_admission_counts_existing_payloads_and_residual_scratch() -> Result<()> {
	let matrix = BoundGate::Id.matrix(MatrixPolicy::default())?;
	let mut b = QuantumRegionBuilder::with_limits(
		1,
		0,
		ProgramLimits {
			max_matrix_bytes: 256,
			..ProgramLimits::default()
		},
	)?;
	let q = b.qubit(0)?;
	b.numerical(matrix.clone(), &[q], &[])?;
	// Independent storage would need two 128-byte payloads and a Gram sum.
	let separate = BoundGate::Id.matrix(MatrixPolicy::default())?;
	expect_true!(matches!(
		b.channel(vec![separate], &[q], 1e-12),
		Err(Error::Budget(_))
	));
	// The failed admission leaves the original identity and next ID intact.
	expect_eq!(b.channel(vec![matrix], &[q], 1e-12)?.index(), 1);
	expect_eq!(b.finish()?.matrix_bytes(), 128);
	Ok(())
}

#[gtest]
fn upgraded_bigint_rationals_keep_large_ratio_and_subnormal_conversion() -> Result<()> {
	use dashu_int::IBig;
	use quest_compile::RBig;
	let denominator = std::ops::Shl::shl(IBig::from(1), 1200usize);
	let numerator = std::ops::Add::add(&denominator, IBig::from(1));
	let angle = Angle::rational_pi(RBig::from_parts_signed(numerator, denominator))?;
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	builder.gate(Gate::Rz(angle), &[builder.qubit(0)?], &[])?;
	let bound = builder.finish()?.bind(&[])?;
	if let Operation::Gate {
		gate: BoundGate::Rz(value),
		..
	} = bound.instructions()[0].operation()
	{
		expect_eq!(*value, std::f64::consts::PI);
	} else {
		fail!("expected Rz")?;
	}
	Ok(())
}

#[gtest]
fn has_dependency_is_irreflexive_and_rejects_foreign_ids() -> Result<()> {
	let mut first = QuantumRegionBuilder::new(1, 0)?;
	let a = first.gate(Gate::H, &[first.qubit(0)?], &[])?;
	let b = first.gate(Gate::X, &[first.qubit(0)?], &[])?;
	let region = first.finish()?;
	expect_false!(region.has_dependency(a, a)?);
	expect_false!(region.has_dependency(b, b)?);
	expect_true!(region.has_dependency(a, b)?);

	let mut other = QuantumRegionBuilder::new(1, 0)?;
	let foreign = other.gate(Gate::Z, &[other.qubit(0)?], &[])?;
	expect_true!(matches!(
		region.has_dependency(foreign, foreign),
		Err(Error::InvalidId)
	));
	expect_true!(matches!(
		region.has_dependency(foreign, a),
		Err(Error::InvalidId)
	));
	expect_true!(matches!(
		region.has_dependency(a, foreign),
		Err(Error::InvalidId)
	));
	Ok(())
}

#[gtest]
fn max_dependencies_enforced_at_exact_limit_and_one_short() -> Result<()> {
	// Default matches the documented 4 << 20 ceiling.
	expect_eq!(ProgramLimits::default().max_dependencies, 4 << 20);

	// Explicit edges via QuantumRegionBuilder::depend: exact limit passes, +1 fails.
	let mut exact_depend = QuantumRegionBuilder::with_limits(
		3,
		0,
		ProgramLimits {
			max_dependencies: 2,
			..ProgramLimits::default()
		},
	)?;
	let d0 = exact_depend.gate(Gate::H, &[exact_depend.qubit(0)?], &[])?;
	let d1 = exact_depend.gate(Gate::X, &[exact_depend.qubit(1)?], &[])?;
	let d2 = exact_depend.gate(Gate::Z, &[exact_depend.qubit(2)?], &[])?;
	exact_depend.depend(d0, d1)?;
	exact_depend.depend(d1, d2)?;
	expect_true!(matches!(exact_depend.depend(d0, d2), Err(Error::Budget(_))));
	let built = exact_depend.finish()?;
	expect_eq!(built.dependency_count(), 2);

	// Dense implicit edges in QuantumRegion::from_parts: exact limit passes, one short fails.
	for (max_dependencies, should_succeed) in [(6, true), (5, false)] {
		let mut b = QuantumRegionBuilder::with_limits(
			3,
			0,
			ProgramLimits {
				max_dependencies,
				..ProgramLimits::default()
			},
		)?;
		let qubits = [b.qubit(0)?, b.qubit(1)?, b.qubit(2)?];
		// Two consecutive 3-qubit barriers produce 3 implicit edges; three produce 6.
		b.barrier(&qubits)?;
		b.barrier(&qubits)?;
		b.barrier(&qubits)?;
		let result = b.finish();
		if should_succeed {
			expect_eq!(result?.dependency_count(), 6);
		} else {
			expect_true!(matches!(result, Err(Error::Budget(_))));
		}
	}

	// Direct from_parts call with explicit edges exceeding max_dependencies.
	let mut source_builder = QuantumRegionBuilder::new(3, 0)?;
	let s0 = source_builder.gate(Gate::H, &[source_builder.qubit(0)?], &[])?;
	let s1 = source_builder.gate(Gate::X, &[source_builder.qubit(1)?], &[])?;
	let s2 = source_builder.gate(Gate::Z, &[source_builder.qubit(2)?], &[])?;
	source_builder.depend(s0, s1)?;
	source_builder.depend(s1, s2)?;
	let source = source_builder.finish()?;
	let tight_limits = ProgramLimits {
		max_dependencies: 1,
		..ProgramLimits::default()
	};
	let rebuilt = QuantumRegion::from_parts(
		source.owner(),
		source.num_qubits(),
		source.num_bits(),
		source.parameter_storage().clone(),
		source.occurrences().clone(),
		source.explicit_edges().clone(),
		tight_limits,
		source.provenance_arc().clone(),
	);
	expect_true!(matches!(rebuilt, Err(Error::Budget(_))));
	Ok(())
}

#[gtest]
fn call_enforces_max_dependencies_at_exact_limit_and_one_short() -> Result<()> {
	let mut def = QuantumRegionBuilder::new(2, 0)?;
	let g0 = def.gate(Gate::H, &[def.qubit(0)?], &[])?;
	let g1 = def.gate(Gate::X, &[def.qubit(1)?], &[])?;
	let g2 = def.gate(Gate::Z, &[def.qubit(1)?], &[])?;
	def.depend(g0, g1)?;
	def.depend(g1, g2)?;
	let unitary = def.finish()?.into_unitary()?;

	for (max_dependencies, should_succeed) in [(3, true), (2, false)] {
		let mut caller = QuantumRegionBuilder::with_limits(
			2,
			0,
			ProgramLimits {
				max_dependencies,
				..ProgramLimits::default()
			},
		)?;
		let q0 = caller.qubit(0)?;
		let q1 = caller.qubit(1)?;
		let a = caller.gate(Gate::H, &[q0], &[])?;
		let b = caller.gate(Gate::X, &[q1], &[])?;
		caller.depend(a, b)?;
		let def_id = caller.define("pair", unitary.clone())?;
		let result = caller.call(def_id, &[q0, q1], &[], &[]);
		if should_succeed {
			expect_eq!(result?.len(), 3);
		} else {
			expect_true!(matches!(result, Err(Error::Budget(_))));
		}
	}
	Ok(())
}
