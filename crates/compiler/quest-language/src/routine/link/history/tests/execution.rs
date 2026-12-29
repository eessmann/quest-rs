//! Direct and prepared observations on every basis input of a diagonal
//! routine. Keep the full complex coefficient including the scalar phase.
#![expect(
	clippy::arithmetic_side_effects,
	reason = "bounded binary64 complex products and differences in the column comparison"
)]
use super::{Linked, load, save, single_wire};
use crate::{
	Angle, GateKind, MatrixPolicy, Numerical, NumericalOperator, Routine,
	quantum::{
		Control,
		ControlState::{One, Zero},
		QuantumRegionBuilder,
	},
	routine::{
		inspect,
		link::{Import, link},
	},
	semantic::CompileLimits,
	ssa::{Captures, CoherentOperation, RoutineAngle, RoutineBody},
	vm::{
		FiniteReplay, GateRequest, InterpreterLimits, MatrixHandler, QuantumBackend,
		QuantumControl,
		direct::prepared::{PreparedInvocations, Progress},
	},
};
use googletest::prelude::*;
use num_complex::Complex64 as C;
use std::io;

struct Column {
	bits: usize,
	coefficient: C,
}

fn high(bits: usize, i: usize) -> bool {
	bits.checked_shr(u32::try_from(i).unwrap_or(u32::MAX))
		.is_some_and(|v| v & 1 != 0)
}

impl Column {
	fn selected(&self, controls: &[QuantumControl]) -> bool {
		controls
			.iter()
			.all(|c| high(self.bits, c.qubit) == c.positive)
	}
}

impl QuantumBackend for Column {
	type Error = io::Error;
	const MATRIX: Option<MatrixHandler<Self>> = Some(|column, request| {
		let [wire] = request.targets else {
			return Err(io::Error::other("expected one matrix wire"));
		};
		if column.selected(request.controls) {
			let bit = usize::from(high(column.bits, *wire));
			let diagonal = request.matrix.view()[(bit, bit)];
			column.coefficient *= if request.adjoint {
				diagonal.conj()
			} else {
				diagonal
			};
		}
		Ok(())
	});
	fn apply_gate(&mut self, request: GateRequest<'_>) -> io::Result<()> {
		let (GateKind::GlobalPhase, [radians]) = (request.gate, request.parameters) else {
			return Err(io::Error::other("expected global phase"));
		};
		if self.selected(request.controls) {
			self.coefficient *=
				C::from_polar(1.0, if request.inverse { -*radians } else { *radians });
		}
		Ok(())
	}
	fn measure(&mut self, _: usize) -> io::Result<bool> {
		Err(io::Error::other("unexpected measurement"))
	}
	fn reset(&mut self, _: usize) -> io::Result<()> {
		Err(io::Error::other("unexpected reset"))
	}
	fn barrier(&mut self, _: &[usize]) -> io::Result<()> {
		Ok(())
	}
}

fn phase(theta: f64, inverse: bool, count: usize) -> Result<Linked> {
	let policy = MatrixPolicy::default();
	let limits = CompileLimits::default();
	let matrix = NumericalOperator::from_fn(2, policy, |row, col| match (row, col) {
		(0, 0) => C::ONE,
		(1, 1) => C::I,
		_ => C::ZERO,
	})?;
	let mut b = QuantumRegionBuilder::new(1, 0)?;
	let argument = Angle::parameter(b.parameter("theta")?)?;
	b.global_phase(argument, &[])?;
	b.numerical(matrix, &[b.qubit(0)?], &[])?;
	let child =
		Routine::<Numerical>::from_region(&b.finish()?, 0.0, policy, limits)?.repeat(count)?;
	let child = if inverse { child.adjoint() } else { child };
	let mut caller = single_wire(&[1])?;
	let RoutineBody::Coherent(body) = &mut caller.routines.first_mut().or_fail()?.body else {
		return Err(io::Error::other("missing caller").into());
	};
	let CoherentOperation::Call(binding) = &mut body.instructions.first_mut().or_fail()?.operation
	else {
		return Err(io::Error::other("missing call").into());
	};
	binding.angles.push(RoutineAngle::Bound {
		radians: theta,
		target: None,
	});
	Ok(link(
		&caller,
		&Captures::default(),
		&[Import::new(caller.routine_id(1), &child)],
		limits,
	)?)
}

fn columns(tick: i8, inverse: bool, count: u8, target: usize) -> Result<()> {
	let theta = f64::from(tick) * 0.125;
	let original = phase(theta, inverse, usize::from(count))?;
	let copy = load(&save(&original)?)?;
	let region = QuantumRegionBuilder::new(3, 0)?.finish()?;
	let mut rest = (0..3).filter(|&q| q != target);
	let zero = rest.next().or_fail()?;
	let one = rest.next().or_fail()?;
	let invoke = |source: &Linked| -> Result<_> {
		let root = source.routine::<Numerical>(source.verified().program().entry)?;
		Ok(inspect::bind(
			&region,
			root,
			&[region.qubit(target)?],
			&[
				Control::new(region.qubit(zero)?, Zero),
				Control::new(region.qubit(one)?, One),
			],
			&[],
			&[],
		)?)
	};
	let limits = InterpreterLimits::default();
	let input = invoke(&original)?;
	let before = PreparedInvocations::new([&input].into_iter(), usize::MAX)?;
	let stale = before.sites().next().or_fail()?;
	let restored = invoke(&copy)?;
	let mut plan = PreparedInvocations::new([&restored].into_iter(), usize::MAX)?;
	let site = plan.sites().next().or_fail()?;
	let progress = || Progress {
		steps: 0,
		context: &[],
		instruction: 0,
		span: None,
		completed_measurements: 0,
		completed_resets: 0,
	};
	for bits in 0..8 {
		let angle = theta
			+ if high(bits, target) {
				std::f64::consts::FRAC_PI_2
			} else {
				0.0
			};
		let phi = if !high(bits, zero) && high(bits, one) {
			angle * f64::from(count)
		} else {
			0.0
		};
		let expected = C::from_polar(1.0, if inverse { -phi } else { phi });
		let mut direct = Column {
			bits,
			coefficient: C::ONE,
		};
		FiniteReplay::new(&restored, usize::MAX)?.run(
			usize::MAX,
			usize::MAX,
			&mut direct,
			None,
			|_| Ok(()),
		)?;
		let mut prepared = Column {
			bits,
			coefficient: C::ONE,
		};
		verify_true!(plan.run(stale, progress(), limits, &mut prepared).is_err())?;
		verify_eq!(prepared.coefficient, C::ONE)?;
		plan.run(site, progress(), limits, &mut prepared)?;
		// At most four products of a unit complex scalar and a phase.
		verify_lt!((direct.coefficient - expected).norm(), 2e-12)?;
		verify_lt!((prepared.coefficient - expected).norm(), 2e-12)?;
	}
	Ok(())
}

#[gtest]
fn stored_actuals_keep_signed_sectors_phase_and_direction() -> Result<()> {
	use proptest::{
		prelude::*,
		test_runner::{Config, RngAlgorithm, TestRng, TestRunner},
	};
	let mut runner = TestRunner::new_with_rng(
		Config {
			cases: 16,
			failure_persistence: None,
			..Config::default()
		},
		TestRng::deterministic_rng(RngAlgorithm::ChaCha),
	);
	runner.run(
		&(-8_i8..9, any::<bool>(), 1_u8..5, 0usize..3),
		|(a, b, c, d)| columns(a, b, c, d).map_err(|err| TestCaseError::fail(err.to_string())),
	)?;
	// Keep the adjoint forwarding row in both callers.
	verify_eq!(
		save(&phase(0.25, true, 1)?)?.len(),
		save(&phase(0.25, true, 1_000_000)?)?.len()
	)
}
