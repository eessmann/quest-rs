mod resources;
use super::super::tests::{complex_flip, matrix_routine, progress, select_x};
use super::FiniteOperations;
use crate::{Complex64 as C, Environment, QubitCount, preparation::Requests};
use googletest::prelude::*;
use quest_compile::{
	Control, ControlState, MatrixPolicy, Numerical, NumericalOperator, QuantumRegionBuilder,
	Routine,
	language::{
		GateKind,
		routine::{BoundInvocation, inspect},
		semantic::CompileLimits,
		vm::{
			DispatchId, GateRequest, InterpreterLimits, MatrixHandler, QuantumBackend,
			QuantumControl, direct::prepared::ProfileOperation,
		},
	},
};

fn signed_matrix_calls(
	left: Routine<Numerical>,
	right: &Routine<Numerical>,
) -> Result<Vec<BoundInvocation>> {
	let caller = QuantumRegionBuilder::new(3, 0)?.finish()?;
	let [a, b, c] = [caller.qubit(0)?, caller.qubit(1)?, caller.qubit(2)?];
	let bind = |gate, target, positive, negative| {
		inspect::bind(
			&caller,
			gate,
			&[target],
			&[
				Control::new(positive, ControlState::One),
				Control::new(negative, ControlState::Zero),
			],
			&[],
			&[],
		)
	};
	Ok(vec![
		bind(left.clone(), a, b, c)?,
		bind(right.adjoint(), a, b, c)?,
		bind(left, c, a, b)?,
		bind(right.repeat(0)?, b, c, a)?,
	])
}

#[gtest]
fn unrelated_local_capture_zero_uses_its_own_matrix_and_actual_wires() -> Result<()> {
	let x = NumericalOperator::from_fn(2, MatrixPolicy::default(), |r, c| {
		C::from(f64::from(r != c))
	})?;
	let calls = signed_matrix_calls(matrix_routine(complex_flip()?)?, &matrix_routine(x)?)?;
	for call in &calls {
		verify_true!(inspect::invocation(call.symbolic()).matrix(0).is_some())?;
	}
	let environment = Environment::builder().build()?;
	let mut requests = Requests::new(&environment.resources.preparation_inputs()?, 3)?;
	let mut observed = Vec::new();
	let mut prepared = FiniteOperations::request(&mut requests, calls.iter(), |op, visits| {
		if let ProfileOperation::Matrix(_, signs) = op {
			observed.push((signs.values().collect::<Vec<_>>(), visits));
		}
	})?;
	verify_eq!(
		observed,
		[(vec![true, false], Some(2)), (vec![true, false], Some(1))]
	)?;
	verify_eq!(prepared.prepared_routine_profiles(), 2)?;
	let active = requests.admit()?;
	verify_eq!(active.preparation_report().matrix_variants, 2)?;
	verify_eq!(active.preparation_report().matrix_pairs, 2)?;
	let (_hold, uploads) = active.reserve(&environment.resources)?;
	let pools = active.materialize()?;
	drop(uploads);
	let sites = prepared.sites().collect::<Vec<_>>();
	let mut vector = environment.state_vector(QubitCount::new(3)?)?;
	for basis in 0..8 {
		vector.init_zero()?;
		for wire in 0..3 {
			if basis & (1 << wire) != 0 {
				vector.x(wire)?;
			}
		}
		for &site in &sites {
			prepared.run(
				site,
				progress(),
				InterpreterLimits::default(),
				&mut vector,
				&pools,
			)?;
		}
		// On b=1,c=0 the two flips cancel except for the input-one
		// phase. On a=1,b=0 the first matrix alone flips c.
		let (output, phase) = match basis {
			1 => (5, C::ONE),
			5 => (1, C::I),
			3 => (3, C::I),
			_ => (basis, C::ONE),
		};
		for row in 0..8 {
			verify_eq!(
				vector.amplitude(row)?,
				if row == output { phase } else { C::ZERO }
			)?;
		}
	}
	Ok(())
}

#[gtest]
fn raw_and_nested_profiles_pay_once_for_each_live_matrix_allocation() -> Result<()> {
	let environment = Environment::builder().build()?;
	let inputs = environment.resources.preparation_inputs()?;
	let left = complex_flip()?;
	let right = complex_flip()?;
	let calls = signed_matrix_calls(matrix_routine(left.clone())?, &matrix_routine(right)?)?;
	let report = |first, raw: &NumericalOperator| -> Result<_> {
		let mut requests = Requests::new(&inputs, 3)?;
		let add_raw = |requests: &mut Requests<'_>| requests.finite_matrix(raw, &[false, true]);
		if first {
			add_raw(&mut requests)?;
		}
		let _operations = FiniteOperations::request(&mut requests, calls.iter(), |_, _| {})?;
		if !first {
			add_raw(&mut requests)?;
		}
		Ok(requests.admit()?.preparation_report())
	};
	let other = complex_flip()?;
	let shared = report(true, &left)?;
	let distinct = report(true, &other)?;
	verify_eq!(shared, report(false, &left)?)?;
	verify_eq!(distinct, report(false, &other)?)?;
	// Opposite control order requires a different embedded pair in
	// either case. Only the padded allocation can be shared.
	verify_eq!(shared.matrix_variants, 3)?;
	verify_eq!(shared.matrix_pairs, 3)?;
	verify_eq!(distinct.matrix_pairs, 3)?;
	verify_eq!(
		distinct.retained_bytes.checked_sub(shared.retained_bytes),
		Some(left.bytes())
	)?;
	// Independent unitary evidence permits explicit controls even
	// when the same allocation also backs an embedded general pair.
	let eligible = left
		.clone()
		.admit_unitary(0., MatrixPolicy::default(), 64)?;
	let calls = signed_matrix_calls(matrix_routine(left)?, &matrix_routine(eligible.clone())?)?;
	for first in [true, false] {
		let mut requests = Requests::new(&inputs, 3)?;
		if first {
			requests.finite_matrix(&eligible, &[false, true])?;
		}
		let _operations = FiniteOperations::request(&mut requests, calls.iter(), |_, _| {})?;
		if !first {
			requests.finite_matrix(&eligible, &[false, true])?;
		}
		let report = requests.admit()?.preparation_report();
		verify_eq!(report.matrix_variants, 3)?;
		verify_eq!(report.matrix_pairs, 2)?;
	}
	Ok(())
}

fn angle_calls() -> Result<[BoundInvocation; 3]> {
	use quest_compile::{Angle, Gate, Unitary};
	let mut gate = QuantumRegionBuilder::new(1, 0)?;
	let theta = gate.parameter("theta")?;
	gate.gate(Gate::Rz(Angle::parameter(theta)?), &[gate.qubit(0)?], &[])?;
	gate.global_phase(Angle::pi(1, 4)?, &[])?;
	let handle = Routine::<Unitary>::from_region(&gate.finish()?, CompileLimits::default())?;
	let mut caller = QuantumRegionBuilder::new(3, 0)?;
	let angle = caller.parameter("alpha")?;
	let caller = caller.finish()?;
	let signs = [Control::new(caller.qubit(0)?, ControlState::Zero)];
	let first = inspect::bind(
		&caller,
		handle.repeat(3)?,
		&[caller.qubit(1)?],
		&signs,
		&[Angle::parameter(angle)?],
		&[(angle, 0.5)],
	)?;
	let second = inspect::bind(
		&caller,
		handle.adjoint(),
		&[caller.qubit(2)?],
		&signs,
		&[Angle::parameter(angle)?],
		&[(angle, 0.25)],
	)?;
	let third = inspect::rebind(&caller, second.symbolic(), &[(angle, -0.)])?;
	Ok([first, second, third])
}

#[gtest]
fn checked_sites_restore_parameters_and_reject_foreign_proofs_before_effects() -> Result<()> {
	use crate::preparation::GateRecipeLibrary;
	use quest_compile::language::vm::RuntimeCause;
	let calls = angle_calls()?;
	let environment = Environment::builder().build()?;
	let inputs = environment.resources.preparation_inputs()?;
	let mut library = GateRecipeLibrary::default();
	let mut requests = Requests::new(&inputs, 3)?.with_library(Some(&mut library));
	let mut observed = Vec::new();
	let mut ops = FiniteOperations::request(&mut requests, calls.iter(), |op, visits| {
		if let ProfileOperation::Gate(gate, signs) = op {
			observed.push((gate, signs.values().collect::<Vec<_>>(), visits));
		}
	})?;
	verify_eq!(ops.prepared_routine_profiles(), 1)?;
	verify_eq!(observed.len(), 2)?;
	for gate in [GateKind::GlobalPhase, GateKind::Rz] {
		verify_true!(observed.contains(&(gate, vec![false], Some(5))))?;
	}
	let admitted = requests.admit()?;
	verify_eq!(admitted.preparation_report().shared_decompositions, 2)?;
	drop(library);
	let (_hold, uploads) = admitted.reserve(&environment.resources)?;
	let pools = admitted.materialize()?;
	drop(uploads);
	let limits = InterpreterLimits::default();
	let sites = ops.sites().collect::<Vec<_>>();
	let proofs = sites
		.iter()
		.map(|&s| ops.check(s, progress(), limits))
		.collect::<std::result::Result<Vec<_>, _>>()?;
	let first = proofs.first().or_fail()?;
	let short = InterpreterLimits {
		steps: first.steps().checked_sub(1).or_fail()?,
		..limits
	};
	let error = ops.check(first.site(), progress(), short).err().or_fail()?;
	verify_true!(matches!(error.cause, RuntimeCause::StepLimit))?;
	verify_eq!(error.completed_measurements, 2)?;
	verify_eq!(error.completed_resets, 1)?;
	let mut other = Requests::new(&inputs, 3)?;
	let mut foreign = FiniteOperations::request(&mut other, calls.iter(), |_, _| {})?;
	let mut vector = environment.state_vector(QubitCount::new(3)?)?;
	let error = foreign
		.run_checked(first, &mut vector, &pools)
		.err()
		.or_fail()?;
	verify_true!(matches!(
		error.cause,
		RuntimeCause::InvalidVerifiedProgram(_)
	))?;
	verify_eq!(vector.amplitude(0)?, C::ONE)?;
	for basis in 0..8 {
		vector.init_zero()?;
		for bit in 0..3 {
			if basis & (1 << bit) != 0 {
				vector.x(bit)?;
			}
		}
		for proof in &proofs {
			let mut steps = None;
			let allocation = allocation_counter::measure(|| {
				steps = Some(ops.run_checked(proof, &mut vector, &pools));
			});
			verify_eq!(steps.or_fail()??, proof.steps())?;
			verify_eq!(allocation.count_total, 0)?;
		}
		// Three forward and two inverse phase terms leave one forward
		// phase. Rz leaves a signed half-angle on each active sector.
		let angle = if basis & 1 == 0 {
			let left = if basis & 2 == 0 { -0.75 } else { 0.75 };
			let right = if basis & 4 == 0 { 0.125 } else { -0.125 };
			left + right + std::f64::consts::FRAC_PI_4
		} else {
			0.0
		};
		for row in 0..8 {
			let expected = if basis == row { C::cis(angle) } else { C::ZERO };
			// Five rotations and five phases, each rounded in binary64.
			verify_that!(vector.amplitude(row)?.re, near(expected.re, 1e-13))?;
			verify_that!(vector.amplitude(row)?.im, near(expected.im, 1e-13))?;
		}
	}
	Ok(())
}

// A counting backend delegates every observed request to the real native
// handler. The same wrapper can count a long run with a single integer.
struct Observe<B, F>(B, F);

impl<B, F> QuantumBackend for Observe<B, F>
where
	B: QuantumBackend<Error = crate::Error>,
	F: FnMut(Option<GateKind>, &[QuantumControl]),
{
	type Error = crate::Error;
	const MATRIX: Option<MatrixHandler<Self>> = Some(|this, request| {
		(this.1)(None, request.controls);
		B::MATRIX.ok_or(crate::Error::Value("missing matrix handler"))?(&mut this.0, request)
	});
	fn apply_prepared_gate(
		&mut self,
		id: DispatchId,
		request: GateRequest<'_>,
	) -> crate::Result<()> {
		(self.1)(Some(request.gate), request.controls);
		self.0.apply_prepared_gate(id, request)
	}
	fn apply_gate(&mut self, request: GateRequest<'_>) -> crate::Result<()> {
		self.0.apply_gate(request)
	}
	fn measure(&mut self, wire: usize) -> crate::Result<bool> {
		self.0.measure(wire)
	}
	fn reset(&mut self, wire: usize) -> crate::Result<()> {
		self.0.reset(wire)
	}
	fn barrier(&mut self, wires: &[usize]) -> crate::Result<()> {
		self.0.barrier(wires)
	}
}

#[derive(Debug, Clone, Copy)]
enum Matrix {
	General,
	Admitted,
	Diagonal,
}

fn select_calls(kind: Matrix, repeat: usize, signs: [bool; 2]) -> Result<[BoundInvocation; 2]> {
	let policy = MatrixPolicy::default();
	let matrix = match kind {
		Matrix::General => complex_flip()?,
		Matrix::Admitted => complex_flip()?.admit_unitary(0., policy, 64)?,
		Matrix::Diagonal => NumericalOperator::from_fn(2, policy, |r, c| match (r, c) {
			(0, 0) => C::I,
			(1, 1) => C::ONE,
			_ => C::ZERO,
		})?
		.admit_unitary(0., policy, 64)?,
	};
	let select = select_x(matrix)?.repeat(repeat)?;
	let caller = QuantumRegionBuilder::new(4, 0)?.finish()?;
	let [a, b, c, d] = [
		caller.qubit(0)?,
		caller.qubit(1)?,
		caller.qubit(2)?,
		caller.qubit(3)?,
	];
	let [left, right] = signs;
	let state = |positive| {
		if positive {
			ControlState::One
		} else {
			ControlState::Zero
		}
	};
	let first = Control::new(a, state(left));
	let second = Control::new(b, state(right));
	Ok([
		inspect::bind(&caller, select.clone(), &[c, d], &[first, second], &[], &[])?,
		inspect::bind(
			&caller,
			select.adjoint(),
			&[d, c],
			&[second, first],
			&[],
			&[],
		)?,
	])
}

#[expect(
	clippy::arithmetic_side_effects,
	reason = "All phases are Gaussian units"
)]
fn selected_column(kind: Matrix, repeat: usize, signs: [bool; 2], basis: usize) -> (usize, C) {
	let mut row = basis;
	let mut phase = C::ONE;
	if signs == [basis & 1 != 0, basis & 2 != 0] {
		for (target, selector, adjoint) in [(4, 8, false), (8, 4, true)] {
			for _ in 0..repeat {
				let inverse = adjoint ^ (row & selector != 0);
				let one = row & target != 0;
				// Conjugation swaps the two diagonal entries, or exchanges
				// the input giving the flip its nontrivial phase.
				if matches!(kind, Matrix::Diagonal) {
					if one {
						phase *= if inverse { -C::I } else { C::I };
					}
				} else {
					if one == inverse {
						phase *= if inverse { -C::I } else { C::I };
					}
					row ^= target;
				}
			}
		}
	}
	(row, phase)
}

fn select_columns(
	environment: &Environment,
	kind: Matrix,
	repeat: usize,
	signs: [bool; 2],
) -> Result<()> {
	use std::collections::BTreeMap;
	let calls = select_calls(kind, repeat, signs)?;
	let mut requests = Requests::new(&environment.resources.preparation_inputs()?, 4)?;
	let mut expected = BTreeMap::new();
	let mut ops = FiniteOperations::request(&mut requests, calls.iter(), |op, visits| {
		let (gate, signs) = match op {
			ProfileOperation::Gate(g, s) => (Some(g), s),
			ProfileOperation::Matrix(_, s) => (None, s),
		};
		let count = expected
			.entry((gate, signs.values().collect::<Vec<_>>()))
			.or_insert(0usize);
		*count = count.saturating_add(visits.unwrap_or(usize::MAX));
	})?;
	let [a, b] = signs;
	let variants = if repeat == 0 {
		0
	} else if a == b {
		2
	} else {
		4
	};
	let admitted = requests.admit()?;
	let report = admitted.preparation_report();
	verify_eq!(report.matrix_variants, variants)?;
	verify_eq!(
		report.matrix_pairs,
		if matches!(kind, Matrix::Admitted) {
			usize::from(repeat != 0)
		} else {
			variants
		}
	)?;
	verify_eq!(report.static_gates, usize::from(repeat != 0))?;
	let (_hold, uploads) = admitted.reserve(&environment.resources)?;
	let pools = admitted.materialize()?;
	drop(uploads);
	let mut vector = environment.state_vector(QubitCount::new(4)?)?;
	let sites = ops.sites().collect::<Vec<_>>();
	for basis in 0..16 {
		vector.init_zero()?;
		for bit in 0..4 {
			if basis & (1 << bit) != 0 {
				vector.x(bit)?;
			}
		}
		let mut observed = BTreeMap::new();
		for &site in &sites {
			let (calls, backend) = ops.backend(site, &mut vector, &pools);
			let mut backend = Observe(backend, |gate, controls: &[QuantumControl]| {
				let key = (
					gate,
					controls.iter().map(|c| c.positive).collect::<Vec<_>>(),
				);
				let uses = observed.entry(key).or_insert(0usize);
				*uses = uses.saturating_add(1);
			});
			calls.run(site, progress(), InterpreterLimits::default(), &mut backend)?;
		}
		verify_eq!(expected, observed)?;
		let (output, phase) = selected_column(kind, repeat, signs, basis);
		for row in 0..16 {
			verify_eq!(
				vector.amplitude(row)?,
				if row == output { phase } else { C::ZERO }
			)?;
		}
	}
	Ok(())
}

#[gtest]
fn native_columns_and_request_counts_follow_select_and_conjugation() -> Result<()> {
	use proptest::test_runner::{Config, RngAlgorithm, TestCaseError, TestRng, TestRunner};
	let environment = Environment::builder().build()?;
	for kind in [Matrix::General, Matrix::Admitted, Matrix::Diagonal] {
		select_columns(&environment, kind, 1, [true, false])?;
	}
	select_columns(&environment, Matrix::General, 0, [false, true])?;
	let mut runner = TestRunner::new_with_rng(
		Config {
			cases: 24,
			failure_persistence: None,
			..Config::default()
		},
		TestRng::deterministic_rng(RngAlgorithm::ChaCha),
	);
	runner.run(
		&(
			proptest::sample::select(vec![Matrix::General, Matrix::Admitted, Matrix::Diagonal]),
			0usize..5,
			proptest::prelude::any::<[bool; 2]>(),
		),
		|(kind, repeat, signs)| {
			select_columns(&environment, kind, repeat, signs)
				.map_err(|e| TestCaseError::fail(e.to_string()))
		},
	)?;
	Ok(())
}
