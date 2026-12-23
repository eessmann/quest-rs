use googletest::prelude::*;
use quest::{
	Complex64, Control, ControlState, Environment, Error, Gate, MatrixPolicy, MemoryBudget,
	NumericalOperator, QuantumRegionBuilder, QubitCount,
};

fn isolated(name: &str, body: impl FnOnce() -> googletest::Result<()>) -> googletest::Result<()> {
	if std::env::var("QUEST_SHARED_MATRIX_TEST").as_deref() == Ok(name) {
		return body();
	}
	let status = std::process::Command::new(std::env::current_exe()?)
		.args(["--exact", name, "--nocapture", "--test-threads=1"])
		.env("QUEST_SHARED_MATRIX_TEST", name)
		.status()?;
	expect_true!(status.success());
	Ok(())
}

fn dense_swap() -> quest::Result<NumericalOperator> {
	let matrix = faer::Mat::from_fn(32, 32, |row, col| {
		let destination = match col {
			0 => 1,
			1 => 0,
			_ => col,
		};
		Complex64::new(f64::from(row == destination), 0.0)
	});
	Ok(NumericalOperator::from_view(
		matrix.as_ref(),
		MatrixPolicy::default(),
	)?)
}

#[gtest]
fn embedded_profiles_exceed_budget_without_disturbing_prepared_program() -> googletest::Result<()> {
	isolated(
		"embedded_profiles_exceed_budget_without_disturbing_prepared_program",
		|| {
			let environment = Environment::builder()
				.memory_budget(MemoryBudget::new(1_200_000))
				.build()?;
			let mut existing = QuantumRegionBuilder::new(6, 0)?;
			existing.gate(Gate::H, &[existing.qubit(0)?], &[])?;
			let mut existing = environment.prepare(
				quest::Program::from_region(existing.finish()?, &[])?
					.verify()?
					.lower()?
					.plan()?,
			)?;
			let before = environment.allocated_bytes();

			let matrix = dense_swap()?;
			let mut builder = QuantumRegionBuilder::new(6, 0)?;
			let targets = (0..5)
				.map(|i| builder.qubit(i))
				.collect::<Result<Vec<_>, _>>()?;
			let control = builder.qubit(5)?;
			for state in [ControlState::Zero, ControlState::One] {
				builder.numerical(matrix.clone(), &targets, &[Control::new(control, state)])?;
			}
			expect_true!(matches!(
				environment.prepare(
					quest::Program::from_region(builder.finish()?, &[])?
						.verify()?
						.lower()?
						.plan()?
				),
				Err(Error::Budget { .. })
			));
			expect_eq!(environment.allocated_bytes(), before);

			let mut register = environment.state_vector(QubitCount::new(6)?)?;
			existing.run(&mut register, &quest::RunInputs::default())?;
			expect_that!(register.amplitude(0)?.re, near(2f64.sqrt().recip(), 1e-12));
			expect_that!(register.amplitude(1)?.re, near(2f64.sqrt().recip(), 1e-12));
			drop(register);
			drop(existing);
			expect_eq!(environment.allocated_bytes(), 0);
			Ok(())
		},
	)
}

#[gtest]
fn two_live_owners_share_native_controls_only_within_their_own_reservation()
-> googletest::Result<()> {
	isolated(
		"two_live_owners_share_native_controls_only_within_their_own_reservation",
		|| {
			// Two 32x32 native pairs and their descriptors fit. A third pair does not.
			let environment = Environment::builder()
				.memory_budget(MemoryBudget::new(600_000))
				.build()?;
			let matrix = dense_swap()?;
			let mut builder = QuantumRegionBuilder::new(6, 0)?;
			let targets = (0..5)
				.map(|i| builder.qubit(i))
				.collect::<Result<Vec<_>, _>>()?;
			let control = builder.qubit(5)?;
			for state in [ControlState::Zero, ControlState::One] {
				let admitted =
					matrix
						.clone()
						.admit_unitary(1e-12, MatrixPolicy::default(), 70_000)?;
				builder.numerical(admitted, &targets, &[Control::new(control, state)])?;
			}
			let plan = quest::Program::from_region(builder.finish()?, &[])?
				.verify()?
				.lower()?
				.plan()?;
			for drop_first in [true, false] {
				let first = environment.prepare(plan.clone())?;
				let bytes = environment.allocated_bytes();
				let second = environment.prepare(plan.clone())?;
				let both = environment.allocated_bytes();
				expect_eq!(both, bytes.saturating_mul(2));
				expect_true!(matches!(
					environment.prepare(plan.clone()),
					Err(Error::Budget { .. })
				));
				expect_eq!(environment.allocated_bytes(), both);
				let mut survivor = if drop_first {
					drop(first);
					second
				} else {
					drop(second);
					first
				};
				expect_eq!(environment.allocated_bytes(), bytes);
				expect_eq!(survivor.prepared_matrix_variants(), 2);
				expect_eq!(survivor.prepared_matrix_pairs(), 1);
				let mut state = environment.state_vector(QubitCount::new(6)?)?;
				survivor.run(&mut state, &quest::RunInputs::default())?;
				expect_that!(state.amplitude(1)?.re, near(1.0, 1e-12));
			}
			expect_eq!(environment.allocated_bytes(), 0);
			Ok(())
		},
	)
}
