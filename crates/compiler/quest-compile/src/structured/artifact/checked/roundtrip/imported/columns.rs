//! Run the synthesized Clifford+T sequence and compare with the analytic
//! H Rz(π/2) action, including the phase of each inactive sector.
#![expect(
	clippy::arithmetic_side_effects,
	reason = "bounded three-wire reference arithmetic"
)]
use super::*;
use num_complex::Complex64 as C;
use quest_language::vm::InterpreterLimits;
use std::f64::consts::{FRAC_1_SQRT_2 as H, FRAC_PI_4};

#[derive(Clone, Copy)]
struct Column([[C; 2]; 4]);

impl QuantumBackend for Column {
	type Error = io::Error;
	fn apply_gate(&mut self, g: GateRequest<'_>) -> io::Result<()> {
		let phase = |angle: f64| C::from_polar(1.0, if g.inverse { -angle } else { angle });
		for (sector, pair) in self.0.iter_mut().enumerate() {
			if !g.controls.iter().all(|c| {
				matches!(c.qubit, 1 | 2) && ((sector << 1) & (1 << c.qubit) != 0) == c.positive
			}) {
				continue;
			}
			let [a, b] = *pair;
			*pair = match (g.gate, g.targets, g.parameters) {
				(GateKind::H, [0], []) => [(a + b) * H, (a - b) * H],
				(GateKind::S, [0], []) => [a, b * phase(2.0 * FRAC_PI_4)],
				(GateKind::Sdg, [0], []) => [a, b * phase(-2.0 * FRAC_PI_4)],
				(GateKind::T, [0], []) => [a, b * phase(FRAC_PI_4)],
				(GateKind::Tdg, [0], []) => [a, b * phase(-FRAC_PI_4)],
				(GateKind::X, [0], []) => [b, a],
				(GateKind::Y, [0], []) => [-C::I * b, C::I * a],
				(GateKind::Z, [0], []) => [a, -b],
				(GateKind::GlobalPhase, [], [t]) => [a * phase(*t), b * phase(*t)],
				_ => return Err(io::Error::other(format!("unexpected gate {g:?}"))),
			};
		}
		Ok(())
	}
	fn measure(&mut self, _: usize) -> io::Result<bool> {
		Err(io::Error::other("unexpected measure"))
	}
	fn reset(&mut self, _: usize) -> io::Result<()> {
		Err(io::Error::other("unexpected reset"))
	}
	fn barrier(&mut self, _: &[usize]) -> io::Result<()> {
		Err(io::Error::other("unexpected barrier"))
	}
}

pub(super) fn compare(
	loaded: &super::super::super::Loaded,
	outer: Option<bool>,
	inverse: bool,
) -> Result<()> {
	let entry = loaded.source.verified().runnable().or_fail()?;
	let width = if outer.is_some() { 8 } else { 4 };
	for i in 0..=width {
		let mut initial = Column([[C::ZERO; 2]; 4]);
		for (j, x) in initial.0.iter_mut().flatten().enumerate() {
			if i == width {
				if j == 0 {
					*x = C::from(H);
				}
				if j + 1 == width {
					*x = C::I * H;
				}
			} else if i == j {
				*x = C::ONE;
			}
		}
		let mut expected = initial;
		let w = C::new(H, H);
		for (sector, pair) in expected.0.iter_mut().enumerate() {
			if sector & 1 == 0 || outer.is_some_and(|sign| sign != (sector & 2 != 0)) {
				continue;
			}
			let [a, b] = *pair;
			*pair = if inverse {
				[(a + b) * H * w, (a - b) * H * w.conj()]
			} else {
				[(a * w.conj() + b * w) * H, (a * w.conj() - b * w) * H]
			};
		}
		let mut plain = initial;
		let mut prepared = initial;
		let limits = InterpreterLimits::default();
		let inputs = RunInputs::default();
		let output = direct::run(entry, &mut plain, &inputs, limits)?;
		verify_eq!(
			direct::run_prepared(entry, &loaded.dispatch, &mut prepared, &inputs, limits)?,
			output
		)?;
		for actual in [plain, prepared] {
			for (a, e) in actual
				.0
				.into_iter()
				.flatten()
				.zip(expected.0.into_iter().flatten())
			{
				// A handful of exact Clifford+T gates evaluated in binary64.
				verify_lt!((a - e).norm(), 2.0e-12)?;
			}
		}
	}
	Ok(())
}

#[gtest]
fn controlled_selection_preserves_phase_on_superpositions_and_its_adjoint() -> Result<()> {
	use quest_language::semantic::builder::imports::GateImports as _;
	let limits = ArtifactLimits::default();
	let selected = synthesized(0)?.select(&synthesized(1)?, limits.compile)?;
	for sign in [false, true] {
		for inverse in [false, true] {
			let state = if sign {
				crate::ControlState::One
			} else {
				crate::ControlState::Zero
			};
			let controlled = selected.controlled(&[state], limits.compile)?;
			let call = if inverse {
				controlled.adjoint()
			} else {
				controlled
			};
			let mut builder = ProgramBuilder::new()?;
			let q = [
				builder.qubit("q", 1)?,
				builder.qubit("branch", 1)?,
				builder.qubit("outer", 1)?,
			];
			let gate = builder.import_gate("rotate", call)?;
			builder.call_gate(&gate, &[], &q, &[])?;
			let (source, _) = builder.into_invocation(limits.compile)?;
			let (path, dispatch) = prepare(&source)?;
			let encoded = Export::new(&source, &path, &dispatch).save(limits, 8)?;
			compare(&load(&encoded, limits, 8)?, Some(sign), inverse)?;
		}
	}
	Ok(())
}
