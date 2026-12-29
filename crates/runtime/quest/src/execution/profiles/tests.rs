use super::PreparedOperations;
use crate::{
	Complex64, Environment, Error, QubitCount, Register, RegisterKind,
	preparation::{GateRecipeLibrary, Pools, Requests},
};
use googletest::prelude::*;
use quest_compile::{
	__macro_support::invoke,
	Angle, Gate, MatrixPolicy, Numerical, NumericalOperator, QuantumRegionBuilder, Routine,
	Unitary,
	language::{
		semantic::CompileLimits,
		ssa::VerifiedRoutineProgram,
		vm::{
			ChannelHandler, DispatchId, GateRequest, InterpreterLimits, MatrixHandler,
			QuantumBackend, RunInputs, RuntimeCause,
			direct::{self, prepared::prepare_dispatch},
		},
	},
};

#[gtest]
fn fixed_lanes_and_both_directions_of_a_shared_body_reuse_constant_actions() -> Result<()> {
	let mut finite = QuantumRegionBuilder::new(1, 0)?;
	finite.gate(Gate::H, &[finite.qubit(0)?], &[])?;
	finite.global_phase(Angle::radians(0.375)?, &[])?;
	let handle =
		Routine::<Unitary>::from_bound(&finite.finish()?.bind(&[])?, CompileLimits::default())?;
	let spare = matrix_routine(complex_flip()?)?;
	let invocation = invoke! {
		routine step[1] = ${handle};
		routine spare[1] = ${spare};
		qubit c; qubit[2] q;
		h c;
		pow(2) @ ctrl @ step c, q;
		adjoint @ negctrl @ step c, q;
	}?;
	let entry = invocation.verified().runnable().or_fail()?;
	let dispatch = prepare_dispatch(entry, InterpreterLimits::default())?;
	verify_eq!(dispatch.gates().count(), 9)?;
	let environment = Environment::builder().build()?;
	let mut library = GateRecipeLibrary::default();
	let mut requests = Requests::new(&environment.resources.preparation_inputs()?, 3)?
		.with_library(Some(&mut library));
	let operations = PreparedOperations::request(&mut requests, &dispatch)?;
	let report = requests.admit()?.preparation_report();
	verify_eq!(operations.fixed_lanes(), 1)?;
	// H in two different bodies, one constant phase, three resolved actions
	// (H is its own adjoint, the phase needs both directions).
	verify_eq!(report.static_gates, 3)?;
	verify_eq!(report.private_decompositions, 0)?;
	verify_eq!(report.shared_decompositions, 3)?;
	verify_eq!(library.len(), 3)?;
	verify_false!(invocation.verified().requirements().matrix())?;
	let owner = invocation.verified();
	let numerical = owner
		.program()
		.routines
		.iter()
		.find(|r| r.kind == quest_compile::language::ssa::RoutineKind::Numerical)
		.or_fail()?;
	let selected = Routine::<Numerical>::from_verified(owner, numerical.id)?;
	let caller = QuantumRegionBuilder::new(3, 0)?.finish()?;
	let call = quest_compile::language::routine::inspect::bind(
		&caller,
		selected,
		&[caller.qubit(2)?],
		&[],
		&[],
		&[],
	)?;
	let mut requests = Requests::new(&environment.resources.preparation_inputs()?, 3)?;
	let mut finite = super::finite::FiniteOperations::request(&mut requests, &[&call], |_, _| {})?;
	let active = requests.admit()?;
	verify_eq!(active.preparation_report().matrix_variants, 1)?;
	verify_eq!(active.preparation_report().static_gates, 0)?;
	let (_held, uploads) = active.reserve(&environment.resources)?;
	let pools = active.materialize()?;
	drop(uploads);
	let site = finite.sites().next().or_fail()?;
	let mut vector = environment.state_vector(QubitCount::new(3)?)?;
	vector.x(2)?;
	finite.run(
		site,
		progress(),
		InterpreterLimits::default(),
		&mut vector,
		&pools,
	)?;
	verify_eq!(vector.amplitude(0)?, Complex64::I)
}

// Measure the native callback alone, excluding the VM's own frames and
// the test trace. Even the first invocation must use pre-admitted buffers.
fn allocation_free(call: impl FnOnce() -> crate::Result<()>) -> crate::Result<()> {
	let mut outcome = Ok(());
	let info = allocation_counter::measure(|| outcome = call());
	if info.count_total != 0 {
		return Err(Error::Value("native dispatch allocated Rust storage"));
	}
	outcome
}

struct Apply<'a, 'env, K: RegisterKind> {
	register: &'a mut Register<'env, K>,
	operations: &'a mut PreparedOperations,
	pools: &'a Pools,
	matrices: Vec<(usize, Vec<bool>, bool)>,
}

impl<K: RegisterKind> QuantumBackend for Apply<'_, '_, K> {
	type Error = Error;
	const CHANNEL: Option<ChannelHandler<Self>> = Some(|backend, request| {
		allocation_free(|| {
			backend
				.operations
				.channel(backend.register, backend.pools, request)
		})
	});
	const MATRIX: Option<MatrixHandler<Self>> = Some(|backend, request| {
		backend.matrices.push((
			request.capture,
			request.controls.iter().map(|c| c.positive).collect(),
			request.adjoint,
		));
		allocation_free(|| {
			backend
				.operations
				.matrix(backend.register, backend.pools, request)
		})
	});

	fn apply_gate(&mut self, gate: GateRequest<'_>) -> crate::Result<()> {
		allocation_free(|| self.operations.gate(self.register, None, gate))
	}
	fn apply_prepared_gate(&mut self, id: DispatchId, gate: GateRequest<'_>) -> crate::Result<()> {
		allocation_free(|| self.operations.gate(self.register, Some(id), gate))
	}
	fn measure(&mut self, _: usize) -> crate::Result<bool> {
		Err(Error::Value("unexpected measurement"))
	}
	fn reset(&mut self, qubit: usize) -> crate::Result<()> {
		allocation_free(|| self.operations.reset(self.register, self.pools, qubit))
	}
	fn barrier(&mut self, _: &[usize]) -> crate::Result<()> {
		Err(Error::Value("unexpected barrier"))
	}
}

#[gtest]
#[expect(
	clippy::arithmetic_side_effects,
	reason = "Products of bounded complex amplitudes"
)]
fn repeated_gates_rebind_angles_wires_and_direction_but_reject_another_publication() -> Result<()> {
	let mut finite = QuantumRegionBuilder::new(1, 0)?;
	let theta = finite.parameter("theta")?;
	finite.gate(Gate::Ry(Angle::parameter(theta)?), &[finite.qubit(0)?], &[])?;
	finite.global_phase(Angle::pi(1, 4)?, &[])?;
	let handle = Routine::<Unitary>::from_region(&finite.finish()?, CompileLimits::default())?;
	let invocation = invoke! {
		routine step(theta)[1] = ${handle};
		gate init a { h a; }
		qubit[3] q;
		init q[0];
		pow(2) @ negctrl @ step(0.5) q[0],q[1];
		adjoint @ negctrl @ step(0.25) q[0],q[2];
	}?;
	let entry = invocation.verified().runnable().or_fail()?;
	let limits = InterpreterLimits::default();
	let dispatch = prepare_dispatch(entry, limits)?;
	let other = prepare_dispatch(entry, limits)?;
	let environment = Environment::builder().build()?;
	let mut requests = Requests::new(&environment.resources.preparation_inputs()?, 3)?;
	let mut operations = PreparedOperations::request(&mut requests, &dispatch)?;
	let admitted = requests.admit()?;
	verify_eq!(admitted.preparation_report().static_gates, 2)?;
	let (_held, _uploads) = admitted.reserve(&environment.resources)?;
	let pools = admitted.materialize()?;
	let mut register = environment.state_vector(QubitCount::new(3)?)?;
	for _ in 0..2 {
		register.init_zero()?;
		direct::run_prepared(
			entry,
			&dispatch,
			&mut Apply {
				register: &mut register,
				operations: &mut operations,
				pools: &pools,
				matrices: vec![],
			},
			&RunInputs::default(),
			limits,
		)?;
		// Ten elementary operations on three wires, each rounded in binary64.
		// On q0=0 the two disjoint rotations leave a relative phase of pi/4.
		let scale = std::f64::consts::FRAC_1_SQRT_2;
		for i in 0..8 {
			let expected = if i & 1 == 1 {
				Complex64::from(if i == 1 { scale } else { 0.0 })
			} else {
				let a = if i & 2 == 0 {
					0.5f64.cos()
				} else {
					0.5f64.sin()
				};
				let b = if i & 4 == 0 {
					0.125f64.cos()
				} else {
					-0.125f64.sin()
				};
				Complex64::cis(std::f64::consts::FRAC_PI_4) * scale * a * b
			};
			verify_that!(register.amplitude(i)?.re, near(expected.re, 1e-13))?;
			verify_that!(register.amplitude(i)?.im, near(expected.im, 1e-13))?;
		}
	}
	// Neither the input proof of a different verified snapshot nor a
	// projected lane table may enter portable execution, even if the
	// unfiltered dispatch of the latter is valid for these inputs.
	register.init_zero()?;
	let inputs = RunInputs::default();
	let stale = select_program(complex_flip()?, 1)?;
	let other_proof = stale.runnable().or_fail()?.admit::<Error>(&inputs)?;
	let projected = direct::prepared::prepare_projected(entry, limits, &|_, _| false)?;
	let valid_proof = dispatch.admit_inputs::<Error>(&inputs)?;
	for (candidate, proof) in [(&dispatch, &other_proof), (&projected, &valid_proof)] {
		let failure = candidate
			.run_admitted(
				&mut Apply {
					register: &mut register,
					operations: &mut operations,
					pools: &pools,
					matrices: vec![],
				},
				proof,
				limits,
			)
			.err()
			.or_fail()?;
		verify_true!(matches!(
			failure.cause,
			RuntimeCause::InvalidVerifiedProgram(_)
		))?;
		verify_eq!(register.amplitude(0)?, Complex64::ONE)?;
	}
	// The second publication is valid for the same snapshot. Its late-bound
	// IDs cannot address the first publication's native operations.
	let outcome = direct::run_prepared(
		entry,
		&other,
		&mut Apply {
			register: &mut register,
			operations: &mut operations,
			pools: &pools,
			matrices: vec![],
		},
		&RunInputs::default(),
		limits,
	);
	verify_true!(matches!(
		outcome.err().or_fail()?.cause,
		RuntimeCause::Backend(Error::Value("foreign dispatch publication"))
	))
}

pub(super) fn select_x(matrix: NumericalOperator) -> Result<Routine<Numerical>> {
	let limits = CompileLimits::default();
	let mut finite = QuantumRegionBuilder::new(1, 0)?;
	finite.numerical(matrix, &[finite.qubit(0)?], &[])?;
	let middle =
		Routine::<Numerical>::from_region(&finite.finish()?, 0., MatrixPolicy::default(), limits)?;
	let mut finite = QuantumRegionBuilder::new(1, 0)?;
	finite.gate(Gate::X, &[finite.qubit(0)?], &[])?;
	let outside = Routine::<Unitary>::from_region(&finite.finish()?, limits)?;
	let arm = middle.conjugated_by(&outside, limits)?;
	Ok(arm.select(&arm.adjoint(), limits)?)
}

fn select_program(matrix: NumericalOperator, repeat: usize) -> Result<VerifiedRoutineProgram> {
	let choice = select_x(matrix)?.repeat(repeat)?;
	let invocation = invoke! {
		routine choose[2] = ${choice};
		qubit[4] q;
		ctrl @ negctrl @ choose q[0], q[1], q[2], q[3];
		adjoint @ negctrl @ ctrl @ choose q[1], q[0], q[3], q[2];
	}?;
	Ok(invocation.verified().clone())
}

pub(in crate::execution) fn matrix_routine(
	matrix: NumericalOperator,
) -> Result<Routine<Numerical>> {
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	builder.numerical(matrix, &[builder.qubit(0)?], &[])?;
	Ok(Routine::<Numerical>::from_region(
		&builder.finish()?,
		0.,
		MatrixPolicy::default(),
		CompileLimits::default(),
	)?)
}

pub(in crate::execution) fn complex_flip() -> Result<NumericalOperator> {
	Ok(NumericalOperator::from_fn(
		2,
		MatrixPolicy::default(),
		|row, col| match (row, col) {
			(0, 1) => Complex64::I,
			(1, 0) => Complex64::ONE,
			_ => Complex64::ZERO,
		},
	)?)
}

#[gtest]
fn four_ordered_profiles_share_a_pair_only_with_individual_dense_evidence() -> Result<()> {
	let environment = Environment::builder().build()?;
	let policy = MatrixPolicy::default();
	let general = complex_flip()?;
	let unitary = general.clone().admit_unitary(0., policy, 64)?;
	let diagonal = NumericalOperator::from_fn(2, policy, |row, col| {
		if row == col {
			Complex64::I
		} else {
			Complex64::ZERO
		}
	})?
	.admit_unitary(0., policy, 64)?;
	for (matrix, pairs) in [(general, 4), (unitary, 1), (diagonal, 4)] {
		for count in [1, 0] {
			let checked = select_program(matrix.clone(), count)?;
			let dispatch =
				prepare_dispatch(checked.runnable().or_fail()?, InterpreterLimits::default())?;
			let mut requests = Requests::new(&environment.resources.preparation_inputs()?, 4)?;
			let _operations = PreparedOperations::request(&mut requests, &dispatch)?;
			let admitted = requests.admit()?;
			let report = admitted.preparation_report();
			verify_eq!(report.matrix_variants, if count == 0 { 0 } else { 4 })?;
			verify_eq!(report.matrix_pairs, if count == 0 { 0 } else { pairs })?;
			// Neither outer signs nor selector reach the conjugation's X.
			verify_eq!(report.static_gates, count)?;
			verify_false!(admitted.requires_density())?;
		}
	}
	Ok(())
}

#[expect(
	clippy::arithmetic_side_effects,
	reason = "Unit Gaussian integers are closed under multiplication"
)]
fn column(basis: usize, repeats: usize) -> (usize, Complex64) {
	let mut row = basis;
	let mut phase = Complex64::ONE;
	if basis & 3 == 1 {
		// The two calls exchange target and selector. X M X sends
		// |0> to i|1> and |1> to |0>. Its adjoint conjugates this phase.
		for (target, selector, adjoint) in [(4, 8, false), (8, 4, true)] {
			for _ in 0..repeats {
				let inverse = adjoint ^ (row & selector != 0);
				if inverse && row & target != 0 {
					phase *= -Complex64::I;
				}
				if !inverse && row & target == 0 {
					phase *= Complex64::I;
				}
				row ^= target;
			}
		}
	}
	(row, phase)
}

#[gtest]
fn rebound_matrix_profiles_match_every_native_column_and_both_directions() -> Result<()> {
	use std::collections::BTreeSet;
	let environment = Environment::builder().build()?;
	let mut register = environment.state_vector(QubitCount::new(4)?)?;
	let general = complex_flip()?;
	let unitary = general
		.clone()
		.admit_unitary(0., MatrixPolicy::default(), 64)?;
	for matrix in [general, unitary] {
		let checked = select_program(matrix, 3)?;
		let entry = checked.runnable().or_fail()?;
		let limits = InterpreterLimits::default();
		let dispatch = prepare_dispatch(entry, limits)?;
		let mut requests = Requests::new(&environment.resources.preparation_inputs()?, 4)?;
		let mut operations = PreparedOperations::request(&mut requests, &dispatch)?;
		let admitted = requests.admit()?;
		let (_held, _uploads) = admitted.reserve(&environment.resources)?;
		let pools = admitted.materialize()?;
		let prepared = dispatch
			.matrices()
			.map(|(key, _, signs)| (key, signs.to_vec()))
			.collect::<BTreeSet<_>>();
		for basis in 0..16 {
			register.init_zero()?;
			for wire in 0..4 {
				if basis & (1 << wire) != 0 {
					register.x(wire)?;
				}
			}
			let mut backend = Apply {
				register: &mut register,
				operations: &mut operations,
				pools: &pools,
				matrices: vec![],
			};
			direct::run_prepared(
				entry,
				&dispatch,
				&mut backend,
				&RunInputs::default(),
				limits,
			)?;
			let actual = backend
				.matrices
				.iter()
				.map(|(key, signs, _)| (*key, signs.clone()))
				.collect::<BTreeSet<_>>();
			verify_eq!(actual, prepared)?;
			verify_eq!(backend.matrices.len(), 12)?;
			verify_eq!(
				backend
					.matrices
					.iter()
					.filter(|(_, _, adjoint)| *adjoint)
					.count(),
				6
			)?;
			let (output, phase) = column(basis, 3);
			for row in 0..16 {
				// A signed permutation is exact in binary64.
				verify_eq!(
					register.amplitude(row)?,
					if row == output {
						phase
					} else {
						Complex64::ZERO
					}
				)?;
			}
		}
	}
	Ok(())
}

#[gtest]
fn channels_and_resets_are_admitted_together_before_a_density_run() -> Result<()> {
	use crate::preparation::{NumericalStamp, RegisterShape};
	use quest_compile::language::{
		semantic::{
			builder::{Builder, CaptureBank, imports::GateImports},
			template::{Files, Invocation},
		},
		ssa::Captures,
	};
	let mut finite = QuantumRegionBuilder::new(2, 0)?;
	// The raw CFG prefix is a physical control. On the first call it is
	// set, so M followed by the same one-operator channel restores a.
	// Reset clears the control and only the channel flips b.
	finite.numerical(
		complex_flip()?,
		&[finite.qubit(0)?],
		&[quest_compile::Control::new(
			finite.qubit(1)?,
			quest_compile::ControlState::One,
		)],
	)?;
	finite.channel(vec![complex_flip()?], &[finite.qubit(0)?], 0.)?;
	finite.reset(finite.qubit(1)?)?;
	let bound = finite.finish()?.bind(&[])?;
	let mut caller = Builder::new()?;
	let mut h = QuantumRegionBuilder::new(1, 0)?;
	h.gate(Gate::H, &[h.qubit(0)?], &[])?;
	caller.import_gate(
		"only_h",
		Routine::<Unitary>::from_region(&h.finish()?, CompileLimits::default())?,
	)?;
	let a = caller.qubit("a", 1)?;
	let b = caller.qubit("b", 1)?;
	let c = caller.qubit("c", 1)?;
	let mut bank = CaptureBank::default();
	for wires in [[a, c.clone()], [b, c]] {
		caller.append_instructions(&mut bank, bound.instructions(), &wires, &[])?;
	}
	let captures = Captures {
		scalars: bank.scalars.into(),
		exact: bank.exact.into(),
		quantum: bank.quantum.into(),
	};
	let (files, limits) = Files::new(
		quest_compile::language::SourceMap::default(),
		vec![],
		CompileLimits::default(),
	)?;
	let invocation = Invocation::structured(caller, &captures, &files, limits)?;
	let entry = invocation.verified().runnable().or_fail()?;
	let limits = InterpreterLimits::default();
	let dispatch = prepare_dispatch(entry, limits)?;
	let environment = Environment::builder().build()?;
	let inputs = environment.resources.preparation_inputs()?;
	let mut requests = Requests::new(&inputs, 3)?;
	let mut operations = PreparedOperations::request(&mut requests, &dispatch)?;
	let admitted = requests.admit()?;
	let (_held, _uploads) = admitted.reserve(&environment.resources)?;
	verify_eq!(admitted.preparation_report().matrix_variants, 1)?;
	let stamp = NumericalStamp::new(&environment.resources, 3, &admitted, &inputs, None);
	let mut vector = environment.state_vector(QubitCount::new(3)?)?;
	verify_true!(matches!(
		stamp.admit_run(RegisterShape::of(&vector), &inputs.fingerprint),
		Err(Error::RegisterMismatch)
	))?;
	let selected = invocation.routine::<Unitary>(*invocation.declarations().first().or_fail()?)?;
	detached_h(&environment, &mut vector, selected)?;

	let pools = admitted.materialize()?;
	let mut register = environment.density_matrix(QubitCount::new(3)?)?;
	let _token = stamp.admit_run(RegisterShape::of(&register), &inputs.fingerprint)?;
	register.init_zero()?;
	register.x(2)?;
	let mut backend = Apply {
		register: &mut register,
		operations: &mut operations,
		pools: &pools,
		matrices: vec![],
	};
	direct::run_prepared(
		entry,
		&dispatch,
		&mut backend,
		&RunInputs::default(),
		limits,
	)?;
	verify_eq!(register.entry(2, 2)?, Complex64::ONE)?;
	// The same admission also drives the native prepared-program backend.
	// The observer above independently checks each allocation.
	let args = RunInputs::default();
	let inputs_fingerprint = inputs.fingerprint;
	let inputs = dispatch.admit_inputs::<Error>(&args)?;
	for _ in 0..2 {
		register.init_zero()?;
		register.x(2)?;
		let token = stamp.admit_run(RegisterShape::of(&register), &inputs_fingerprint)?;
		stamp.verify_token(&token, RegisterShape::of(&register))?;
		let output = register.run_admitted(|register| -> Result<_> {
			Ok(operations.run_admitted(&pools, register, &inputs, limits)?)
		})?;
		verify_eq!(output.completed_resets, 2)?;
		verify_eq!(output.completed_measurements, 0)?;
		for row in 0..8 {
			for col in 0..8 {
				verify_eq!(
					register.entry(row, col)?,
					Complex64::from(f64::from(row == 2 && col == 2))
				)?;
			}
		}
	}
	Ok(())
}

/// Edit only the two caller modifiers, then check the edited graph with
/// the original immutable bank. The target and selector swap between uses.
fn rebind_calls(
	graph: &VerifiedRoutineProgram,
	repeat: usize,
	profiles: [[bool; 2]; 2],
) -> Result<VerifiedRoutineProgram> {
	use quest_compile::{
		ControlState,
		language::ssa::{InstructionKind as K, RepeatCount, Repetition},
	};
	let mut candidate = graph.program().clone();
	let mut profiles = profiles.into_iter();
	for item in candidate
		.blocks
		.iter_mut()
		.flat_map(|block| &mut block.instructions)
	{
		if let K::Call { modifiers, .. } = &mut item.kind {
			modifiers.repeat = Repetition::Fixed(RepeatCount::ONE.checked_mul(repeat)?);
			modifiers.controls = profiles
				.next()
				.or_fail()?
				.map(|positive| {
					if positive {
						ControlState::One
					} else {
						ControlState::Zero
					}
				})
				.to_vec();
		}
	}
	verify_eq!(profiles.len(), 0)?;
	Ok(candidate.verify_with_captures(graph.captures().clone(), CompileLimits::default())?)
}

#[gtest]
fn million_repeats_prepare_the_same_resources_with_the_same_allocation_cost() -> Result<()> {
	let environment = Environment::builder().build()?;
	let inputs = environment.resources.preparation_inputs()?;
	// Linking a modified handle creates a forwarding definition. Vary
	// the stored call count in an otherwise identical, rechecked graph.
	let graph = select_program(complex_flip()?, 1)?;
	let measure = |repeat: usize| -> Result<_> {
		let checked = rebind_calls(&graph, repeat, [[true, false], [false, true]])?;
		let entry = checked.runnable().or_fail()?;
		let prepare = || -> Result<_> {
			let dispatch = prepare_dispatch(entry, InterpreterLimits::default())?;
			let mut requests = Requests::new(&inputs, 4)?;
			let operations = PreparedOperations::request(&mut requests, &dispatch)?;
			Ok((operations, requests.admit()?))
		};
		let mut result = None;
		let info = allocation_counter::measure(|| result = Some(prepare()));
		let (_operations, admitted) = result.or_fail()??;
		let report = admitted.preparation_report();
		Ok((report, info.count_total, info.bytes_total, info.bytes_max))
	};
	verify_eq!(measure(1)?, measure(1_000_000)?)
}

fn check_allowance(
	environment: &Environment,
	repeat: usize,
	native: bool,
	profiles: [[bool; 2]; 2],
) -> Result<()> {
	let mut matrix = complex_flip()?;
	if native {
		matrix = matrix.admit_unitary(0., MatrixPolicy::default(), 64)?;
	}
	let graph = rebind_calls(&select_program(matrix, 1)?, repeat, profiles)?;
	let dispatch = prepare_dispatch(graph.runnable().or_fail()?, InterpreterLimits::default())?;
	let inputs = environment.resources.preparation_inputs()?;
	let before = environment.allocated_bytes();
	let prepare = |available| -> crate::Result<_> {
		let mut inputs = inputs;
		inputs.available = available;
		let mut requests = Requests::new(&inputs, 4)?;
		let operations = PreparedOperations::request(&mut requests, &dispatch)?;
		Ok((operations, requests.admit()?))
	};
	// Use each public shortfall to try the next peak. This covers temporary
	// transfer buffers and overlapping growth, even after the final charge.
	let mut peak = 0;
	let (operations, admitted) = loop {
		match prepare(peak) {
			Err(Error::Budget { requested, .. }) if requested > peak => peak = requested,
			result => break result?,
		}
	};
	let short = peak.checked_sub(1).or_fail()?;
	verify_true!(
		matches!(prepare(short), Err(Error::Budget { requested, available }) if requested == peak && available == short)
	)?;
	verify_eq!(environment.allocated_bytes(), before)?;
	let report = admitted.preparation_report();
	let active = usize::from(repeat != 0);
	// Each distinct outer sign sequence extends to two selectors.
	let [left, right] = profiles;
	let variants = if repeat == 0 {
		0
	} else if left == right {
		2
	} else {
		4
	};
	verify_eq!(report.matrix_pairs, if native { active } else { variants })?;
	verify_eq!(report.matrix_variants, variants)?;
	let (held, uploads) = admitted.reserve(&environment.resources)?;
	verify_le!(
		environment.allocated_bytes(),
		before.checked_add(peak).or_fail()?
	)?;
	let mut result = None;
	let allocated = allocation_counter::measure(|| result = Some(admitted.materialize()));
	let pools = result.or_fail()??;
	drop(uploads);
	verify_eq!(allocated.count_total, 0)?;
	verify_eq!(
		environment.allocated_bytes(),
		before.checked_add(report.retained_bytes).or_fail()?
	)?;
	drop((pools, operations, held));
	verify_eq!(environment.allocated_bytes(), before)
}

#[gtest]
fn exact_peak_admits_and_one_byte_short_never_commits() -> Result<()> {
	use proptest::test_runner::{Config, RngAlgorithm, TestCaseError, TestRng, TestRunner};
	let environment = Environment::builder().build()?;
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
			0usize..1_000_001,
			proptest::bool::ANY,
			proptest::prelude::any::<[[bool; 2]; 2]>(),
		),
		|(repeat, native, profiles)| {
			check_allowance(&environment, repeat, native, profiles)
				.map_err(|e| TestCaseError::fail(e.to_string()))
		},
	)?;
	check_allowance(&environment, 0, false, [[false, true]; 2])
}

pub(super) fn progress() -> quest_compile::language::vm::direct::prepared::Progress<'static> {
	quest_compile::language::vm::direct::prepared::Progress {
		steps: 7,
		instruction: 13,
		span: None,
		context: &[],
		completed_measurements: 2,
		completed_resets: 1,
	}
}

fn detached_h(
	environment: &Environment,
	vector: &mut Register<'_, crate::StateVector>,
	selected: Routine<Unitary>,
) -> Result<()> {
	// A finite caller of the detached H does not reach the channel,
	// reset or numerical operation of the publication's main entry.
	use crate::preparation::{NumericalStamp, RegisterShape};
	let inputs = environment.resources.preparation_inputs()?;
	let limits = InterpreterLimits::default();
	let caller = QuantumRegionBuilder::new(3, 0)?.finish()?;
	let call = quest_compile::language::routine::inspect::bind(
		&caller,
		selected,
		&[caller.qubit(1)?],
		&[],
		&[],
		&[],
	)?;
	let mut selected_requests = Requests::new(&inputs, 3)?;
	let mut prepared =
		super::finite::FiniteOperations::request(&mut selected_requests, &[&call], |_, _| {})?;
	let active = selected_requests.admit()?;
	verify_eq!(prepared.prepared_routine_profiles(), 1)?;
	verify_eq!(active.preparation_report().static_gates, 1)?;
	verify_eq!(active.preparation_report().matrix_variants, 0)?;
	verify_false!(active.requires_density())?;
	let (reserved, upload) = active.reserve(&environment.resources)?;
	let selected_stamp = NumericalStamp::new(&environment.resources, 3, &active, &inputs, None);
	let selected_pools = active.materialize()?;
	drop(upload);
	let _token = selected_stamp.admit_run(RegisterShape::of(vector), &inputs.fingerprint)?;
	let site = prepared.sites().next().or_fail()?;
	vector.init_zero()?;
	prepared.run(site, progress(), limits, vector, &selected_pools)?;
	for i in 0..8 {
		// A single Hadamard needs only one binary64 rounding.
		let amplitude = if matches!(i, 0 | 2) {
			std::f64::consts::FRAC_1_SQRT_2
		} else {
			0.
		};
		verify_that!(vector.amplitude(i)?.re, near(amplitude, 2e-16))?;
		verify_eq!(vector.amplitude(i)?.im.to_bits(), 0.0f64.to_bits())?;
	}
	drop((selected_pools, prepared, reserved));

	Ok(())
}
