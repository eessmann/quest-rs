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

fn exercise(id: &str, built: Built) -> Result<()> {
	let plan = built.compile()?;
	let width = plan.num_qubits();
	let fixture = Fixture::new(&plan)?;
	let inputs = RunInputs::default();
	if plan.quantum_payloads().is_empty() && plan.oracle_captures().is_empty() {
		let starts = if id == "sparse-register" {
			verify_eq!(width, 1_000_000)?;
			runner::starts(2)?
				.into_iter()
				.map(|state| state.on_wires(&[1, 999_999]))
				.collect()
		} else {
			runner::starts(width)?
		};
		runner::exercise_with(
			&fixture.source,
			&inputs,
			&Expected::Complete,
			&fixture.captures,
			width,
			starts,
		)?;
		return Ok(());
	}
	verify_that!(width, le(8))?;
	let channel = plan
		.quantum_payloads()
		.values()
		.any(|p| matches!(p, QuantumPayload::Channel { .. }));
	let mut starts = Vec::new();
	let dim = 1usize << width;
	// Populate every control sector, including mixed-sign profiles.
	let uniform = (0..dim)
		.map(|i| Ok((i, C::from(f64::from(u32::try_from(dim)?).sqrt().recip()))))
		.collect::<Result<Vec<_>>>()?;
	for density in [false, true] {
		if (!density && channel)
			|| (density && (width > 6 || id == "zero-projection" || id == "qsvt"))
		{
			continue;
		}
		if width <= 4 {
			for column in 0..dim {
				starts.push(Dense::new(&plan, &[(column, C::ONE)], density, 0));
			}
		}
		starts.push(Dense::new(&plan, &uniform, density, 3));
	}
	verify_false!(starts.is_empty())?;
	let expected = if id == "zero-projection" {
		Expected::InvalidProjection
	} else {
		Expected::Complete
	};
	fixture.compare(starts, &inputs, &expected)?;
	Ok(())
}

pub(in super::super) fn compare() -> Result<BTreeMap<&'static str, usize>> {
	let mut counts = BTreeMap::<_, usize>::new();
	for family in [
		compiler::programs,
		examples::programs,
		native::programs,
		oracles::programs,
		collective::programs,
		transform::programs,
	] {
		for (id, program) in family()? {
			let count = counts.entry(id).or_default();
			exercise(id, program)
				.with_failure_message(|| format!("fixture {id} binding {count}"))?;
			*count = count.saturating_add(1);
		}
	}
	for id in raw::compare()? {
		verify_true!(counts.insert(id, 1).is_none())?;
	}
	Ok(counts)
}
