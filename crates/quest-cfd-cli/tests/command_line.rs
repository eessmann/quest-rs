//! The binary's own contract: flags reach the catalogue, and every outcome is one JSON report.
#![allow(
	clippy::panic_in_result_fn,
	clippy::indexing_slicing,
	reason = "Bounded JSON report assertions"
)]
use serde_json::Value;

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

fn run(arguments: &[&str]) -> Result<(bool, Value)> {
	let output = std::process::Command::new(env!("CARGO_BIN_EXE_quest-cfd-cli"))
		.args(arguments)
		.output()?;
	Ok((
		output.status.success(),
		serde_json::from_slice(&output.stdout)?,
	))
}

#[test]
fn a_classical_reference_is_reported_in_its_envelope() -> Result {
	let (succeeded, report) = run(&["reference", "--case", "burgers"])?;
	assert!(succeeded);
	assert_eq!(report["status"], "classical-reference-executed");
	assert_eq!(report["quantum_execution"], false);
	assert_eq!(report["benchmark_convergence_established"], false);
	let reference = &report["reference"];
	assert_eq!(reference["case"], "burgers");
	assert_eq!(reference["kind"], "burgers");
	assert_eq!(reference["independent_dimension"], 8);
	assert_eq!(reference["time"], 0.1);
	Ok(())
}

#[test]
fn a_flag_its_case_does_not_take_fails_by_name() -> Result {
	let (succeeded, report) = run(&["reference", "--case", "burgers", "--mesh", "2"])?;
	assert!(!succeeded);
	assert_eq!(report["status"], "rejected-or-failed");
	assert!(
		report["reason"]
			.as_str()
			.is_some_and(|reason| reason.contains("mesh"))
	);
	Ok(())
}

#[test]
fn a_flag_its_lift_does_not_take_fails_by_name() -> Result {
	for (arguments, flag) in [
		(vec!["build", "--carleman-order", "2"], "--carleman-order"),
		(
			vec![
				"estimate",
				"--lift",
				"carleman",
				"--configuration-cells",
				"1",
			],
			"--configuration-cells",
		),
		// Without a lift, a classical reference takes no lift flag at all.
		(
			vec!["reference", "--certify-carleman"],
			"--certify-carleman",
		),
	] {
		let (succeeded, report) = run(&arguments)?;
		assert!(!succeeded);
		assert_eq!(report["status"], "rejected-or-failed");
		assert!(
			report["reason"]
				.as_str()
				.is_some_and(|reason| reason.contains(flag)),
			"{flag}: {report}"
		);
	}
	Ok(())
}
