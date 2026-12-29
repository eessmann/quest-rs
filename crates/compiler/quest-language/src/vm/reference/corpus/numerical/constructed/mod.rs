//! Distinct bindings of the Rust program construction sites in sites.txt.
//! Every program enters via its original frontend, before SSA optimization.
mod collective;
mod compiler;
mod examples;
mod native;
mod oracles;
mod raw;
mod transform;

use super::{C, Dense, Expected, Fixture, Mat, RunInputs, freeze, phased_flip, runner};
use googletest::{Result, prelude::*};
use quest_compile::{
	Angle, BoundGate, Constructed, Control,
	ControlState::{One, Zero},
	Gate, MatrixPolicy, NumericalOperator, OracleFragment, Program, ProgramBuilder, QuantumPayload,
	QuantumRegionBuilder as Region,
	language::GateKind as G,
};
use std::collections::BTreeMap;

type Built = Program<Constructed>;
type Cases = Vec<(&'static str, Built)>;

fn direct(region: Region) -> Result<Built> {
	Ok(Program::from_region(region.finish()?, &[])?)
}

fn op(matrix: Mat<C>) -> Result<NumericalOperator> {
	Ok(NumericalOperator::from_view(
		matrix,
		MatrixPolicy::default(),
	)?)
}

fn x() -> Result<NumericalOperator> {
	op(Mat::from_fn(2, 2, |r, c| C::from(f64::from(r != c))))
}

fn single(gate: Gate) -> Result<OracleFragment> {
	let mut body = Region::new(1, 0)?;
	body.gate(gate, &[body.qubit(0)?], &[])?;
	freeze(body)
}

#[derive(Clone, Copy)]
enum Check {
	Standard,
	SparseRegister,
	StateVector,
	InvalidProjection,
	SwapProfiles,
}

fn exercise(check: Check, built: Built) -> Result<()> {
	let plan = built.compile()?;
	let width = plan.num_qubits();
	let fixture = Fixture::new(&plan)?;
	let inputs = RunInputs::default();
	let sparse = match check {
		Check::Standard => plan.quantum_payloads().is_empty() && plan.oracle_captures().is_empty(),
		Check::SparseRegister => true,
		Check::StateVector | Check::InvalidProjection | Check::SwapProfiles => false,
	};
	if sparse {
		let starts = if matches!(check, Check::SparseRegister) {
			verify_eq!(width, 1_000_000)?;
			runner::starts(2)?
				.into_iter()
				.map(|state| state.on_wires(&[1, 999_999]))
				.collect()
		} else {
			runner::starts(width)?
		};
		fixture.compare(starts, &inputs, &Expected::Complete)?;
		return Ok(());
	}
	verify_that!(width, le(8))?;
	if matches!(check, Check::SwapProfiles) {
		verify_eq!(width, 6)?;
		fixture.check_pure(&[(0, C::ONE)], &[(1, C::ONE)])?;
		// The negative control swaps 0 and 1. The positive control
		// swaps 32 and 33. The other two components stay untouched.
		let a = C::from(0.5);
		let neg_a = C::from(-0.5);
		let b = C::new(0., 0.5);
		let neg_b = C::new(0., -0.5);
		fixture.check_pure(
			&[(1, a), (2, neg_a), (32, b), (34, neg_b)],
			&[(0, a), (2, neg_a), (33, b), (34, neg_b)],
		)?;
	}
	let channel = plan
		.quantum_payloads()
		.values()
		.any(|p| matches!(p, QuantumPayload::Channel(_)));
	let density = width <= 6 && !matches!(check, Check::InvalidProjection | Check::StateVector);
	verify_true!(!channel || density)?;
	if !channel {
		columns::<false>(&fixture, check)?;
	}
	if density {
		columns::<true>(&fixture, check)?;
	}
	Ok(())
}

fn columns<const DENSITY: bool>(fixture: &Fixture<'_>, check: Check) -> Result<()> {
	let plan = fixture.plan;
	let width = plan.num_qubits();
	let mut starts = Vec::new();
	let dim = 1usize << width;
	// Populate every control sector, including mixed-sign profiles.
	let uniform = (0..dim)
		.map(|i| Ok((i, C::from(f64::from(u32::try_from(dim)?).sqrt().recip()))))
		.collect::<Result<Vec<_>>>()?;
	if width <= 4 {
		for column in 0..dim {
			starts.push(Dense::<DENSITY>::new(plan, &[(column, C::ONE)], 0));
		}
	} else if matches!(check, Check::Standard) {
		// Distinct phases make a permutation visible even on a
		// wide input whose control sectors all have equal weight.
		let phased = uniform
			.iter()
			.map(|&(i, amplitude)| {
				let phase = f64::from(u32::try_from(i)?) * 0.125;
				Ok((i, C::from_polar(amplitude.re, phase)))
			})
			.collect::<Result<Vec<_>>>()?;
		starts.push(Dense::<DENSITY>::new(plan, &phased, 0));
	}
	starts.push(Dense::<DENSITY>::new(plan, &uniform, 3));
	verify_false!(starts.is_empty())?;
	let expected = if matches!(check, Check::InvalidProjection) {
		Expected::InvalidProjection
	} else {
		Expected::Complete
	};
	fixture.compare(starts, &RunInputs::default(), &expected)?;
	Ok(())
}

pub(in super::super) fn compare() -> Result<BTreeMap<&'static str, usize>> {
	type Family = fn() -> Result<Cases>;
	let mut counts = BTreeMap::<_, usize>::new();
	let families: &[(Family, Check)] = &[
		(compiler::programs, Check::Standard),
		(compiler::sparse_register, Check::SparseRegister),
		(examples::programs, Check::Standard),
		(native::programs, Check::Standard),
		(native::zero_projections, Check::InvalidProjection),
		(native::swap_profiles, Check::SwapProfiles),
		(oracles::programs, Check::Standard),
		(collective::programs, Check::Standard),
		(transform::programs, Check::StateVector),
	];
	for &(family, check) in families {
		for (id, program) in family()? {
			let count = counts.entry(id).or_default();
			exercise(check, program)
				.with_failure_message(|| format!("fixture {id} binding {count}"))?;
			*count = count.saturating_add(1);
		}
	}
	for id in raw::compare()? {
		verify_true!(counts.insert(id, 1).is_none())?;
	}
	Ok(counts)
}
