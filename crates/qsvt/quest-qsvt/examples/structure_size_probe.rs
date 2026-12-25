//! PROTOTYPE for issue 122: how large is a stored QSVT transform?
#![allow(clippy::all, clippy::pedantic, clippy::restriction, clippy::nursery)]
use quest_compile::{Angle, Control, ControlState, Gate, ProgramLimits, QuantumRegionBuilder};
use quest_qsp::{PhaseSequence, WxSymmetric};
use quest_qsvt::encoding::DenseEncodingBuilder;
use quest_qsvt::transform::TransformBuilder;
use quest_qsvt::{Complex64 as C, NumericalPolicy};
use std::time::Instant;
fn main() -> Result<(), Box<dyn std::error::Error>> {
	let policy = NumericalPolicy { max_bytes: 1 << 36 };
	let matrix = faer::Mat::from_fn(1, 1, |_, _| C::new(0.3, 0.4));
	let encoding = DenseEncodingBuilder::new(matrix.as_ref(), policy)?.normalization(1.0)?.build()?;
	let oracle = encoding.oracle().clone();
	let wires = oracle.num_qubits();
	for degree in [1_000usize, 8_105, 100_000] {
		let start = Instant::now();
		let limits = ProgramLimits { max_matrix_bytes: 1 << 36, max_operations: 1 << 28, ..ProgramLimits::default() };
		let mut b = QuantumRegionBuilder::with_limits(wires + 1, 0, limits)?;
		let q = (0..=wires).map(|i| b.qubit(i)).collect::<Result<Vec<_>, _>>()?;
		let clean = [Control::new(q[0], ControlState::Zero)];
		for k in 0..degree {
			b.gate(Gate::X, &[q[wires]], &clean)?;
			b.gate(Gate::Rz(Angle::radians(0.1 + k as f64 * 1e-7)?), &[q[wires]], &[])?;
			b.gate(Gate::X, &[q[wires]], &clean)?;
			b.oracle(&oracle, &q[..wires], &[])?;
		}
		let region = b.finish()?.bind(&[])?;
		let (seconds, bytes) = (start.elapsed().as_secs_f64(), region.retained_bytes()?);
		println!("structured, degree {degree}: {:.1} MB, {:.0} bytes per degree, built in {seconds:.2} s", bytes as f64 / 1e6, bytes as f64 / degree as f64);
		if degree <= 8_105 {
			let start = Instant::now();
			let mut phases: Vec<f64> = (0..=degree).map(|k| 0.1 + 1e-6 * k.min(degree - k) as f64).collect();
			phases[0] = phases[degree];
			let t = TransformBuilder::new().encoding(encoding.clone()).standard(PhaseSequence::<WxSymmetric>::builder(phases).build()?).build()?;
			println!("  today's dense route: {:.1} MB, built in {:.2} s", t.main().retained_bytes()? as f64 / 1e6, start.elapsed().as_secs_f64());
		}
	}
	Ok(())
}
