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

// Deduplication of cloned matrices and signed profiles is a ledger property, tested
// inside `quest` against the matrix-variant kind. This is the one end-to-end budget test.
#[gtest]
fn different_signed_profiles_exceed_budget_without_disturbing_prepared_program()
-> googletest::Result<()> {
	isolated(
		"different_signed_profiles_exceed_budget_without_disturbing_prepared_program",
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
