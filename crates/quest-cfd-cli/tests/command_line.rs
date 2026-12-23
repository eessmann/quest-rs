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

/// Why a rejected command line failed.
fn rejection(arguments: &str) -> Result<String> {
	let (succeeded, report) = run(&arguments.split_whitespace().collect::<Vec<_>>())?;
	assert!(!succeeded, "{arguments}");
	assert_eq!(report["status"], "rejected-or-failed", "{arguments}");
	Ok(report["reason"].as_str().ok_or("no reason")?.to_owned())
}

/// Each reason has to name the flag as it is typed, and no field of a library request.
fn assert_names_the_flag(cases: &[(&str, &str)]) -> Result {
	for &(arguments, flag) in cases {
		let reason = rejection(arguments)?;
		let named = reason
			.split(|c: char| !(c.is_alphanumeric() || c == '-'))
			.any(|word| word == flag);
		assert!(named && !reason.contains('_'), "{arguments}: {reason}");
	}
	Ok(())
}

#[test]
fn a_flag_its_case_does_not_take_fails_by_name() -> Result {
	assert_names_the_flag(&[
		("reference --case burgers --mesh 2", "--mesh"),
		("reference --case burgers --reynolds 100", "--reynolds"),
		("reference --case smoke --cells 2", "--cells"),
		(
			"reference --case smoke --initial-amplitude 0.1",
			"--initial-amplitude",
		),
		(
			"reference --case burgers --cylinder-sectors 8",
			"--cylinder-sectors",
		),
		(
			"reference --case burgers --cylinder-layers 2",
			"--cylinder-layers",
		),
	])
}

#[test]
fn a_flag_its_lift_does_not_take_fails_by_name() -> Result {
	assert_names_the_flag(&[
		("build --carleman-order 2", "--carleman-order"),
		(
			"estimate --lift carleman --configuration-cells 1",
			"--configuration-cells",
		),
		("build --ensemble point", "--ensemble"),
		(
			"build --lift carleman --carleman-scale 1 --certify-carleman",
			"--certify-carleman",
		),
		(
			"estimate --lift carleman --certify-carleman",
			"--certify-carleman",
		),
		// Without a lift, a classical reference takes no lift flag at all.
		("reference --certify-carleman", "--certify-carleman"),
		("reference --center 1", "--center"),
	])
}

#[test]
fn a_case_flag_with_a_bad_value_fails_by_name() -> Result {
	assert_names_the_flag(&[
		(
			"reference --case smoke --physical-order 3",
			"--physical-order",
		),
		("reference --case smoke --reynolds 0", "--reynolds"),
		("reference --case tgv2d --reynolds 7", "--reynolds"),
		("reference --case tgv2d --mesh 0", "--mesh"),
		("reference --case tgv3d --mesh 4294967295", "--mesh"),
		("reference --case burgers --cells 0", "--cells"),
		("reference --case kdv --cells 1", "--cells"),
		(
			"reference --case burgers --initial-amplitude 1",
			"--initial-amplitude",
		),
		(
			"reference --case kdv --initial-amplitude nan",
			"--initial-amplitude",
		),
		(
			"reference --case shedding2d --cylinder-sectors 3",
			"--cylinder-sectors",
		),
		(
			"reference --case shedding2d --cylinder-layers 9",
			"--cylinder-layers",
		),
		("reference --case burgers --dt 0", "--dt"),
		("reference --case burgers --steps 0", "--steps"),
		(
			"solve --case burgers --cells 1 --lift carleman --carleman-order 1 --residual 0",
			"--residual",
		),
	])
}

#[test]
fn a_lift_or_history_flag_with_a_bad_value_fails_by_name() -> Result {
	assert_names_the_flag(&[
		("build --configuration-extent 0", "--configuration-extent"),
		("build --configuration-cells 0", "--configuration-cells"),
		("build --configuration-order 3", "--configuration-order"),
		("build --regularization-width 0", "--regularization-width"),
		("build --center nan", "--center"),
		("build --center 1", "--center"),
		(
			"build --lift carleman --carleman-order 0",
			"--carleman-order",
		),
		(
			"build --lift carleman --carleman-scale 0",
			"--carleman-scale",
		),
		("build --horizon 0", "--horizon"),
		("build --slabs 0", "--slabs"),
		("build --temporal-order 3", "--temporal-order"),
		("estimate --slabs 0", "--slabs"),
		(
			"estimate --lift carleman --temporal-coefficients 0",
			"--temporal-coefficients",
		),
		("estimate --statevector-budget x", "--statevector-budget"),
	])
}

/// The report of a command line that succeeds.
fn report(arguments: &str) -> Result<Value> {
	let (succeeded, report) = run(&arguments.split_whitespace().collect::<Vec<_>>())?;
	assert!(succeeded, "{arguments}: {report}");
	Ok(report)
}

/// The smallest history that the command line can solve: two coordinates on two slabs.
const SMALLEST: &str = "--case burgers --cells 1 --lift carleman --carleman-order 1";

#[test]
fn build_reports_the_history_it_assembled() -> Result {
	let built = report("build --case burgers --lift carleman --carleman-order 2")?;
	assert_eq!(built["status"], "construction-only");
	assert_eq!(built["quantum_execution"], false);
	assert_eq!(built["lift"]["kind"], "carleman");
	// Eight coordinates have 44 monomials of degree one or two, at two nodes of two slabs.
	assert_eq!(built["lift"]["lifted_dimension"], 44);
	assert_eq!(built["history_dimension"], 176);
	let at_rest = report("build --lift carleman --center 0,0,0,0,0")?;
	assert_eq!(at_rest["status"], "exact-zero-trajectory");
	assert_eq!(at_rest["history_construction_required"], false);
	Ok(())
}

#[test]
fn solve_reports_its_residual_and_a_readout_of_its_own_lift() -> Result {
	let solved = report(&format!("solve {SMALLEST} --no-certify"))?;
	assert_eq!(solved["construction"]["history_dimension"], 8);
	assert_eq!(solved["physical_convergence_established"], false);
	let solve = &solved["solve"];
	assert_eq!(solve["status"], "quantum-circuit-reference-executed");
	assert!(
		solve["relative_residual"]
			.as_f64()
			.is_some_and(|residual| residual < 0.01)
	);
	let readout = &solved["final_readout"];
	assert_eq!(readout["readout"], "moments");
	assert_eq!(readout["time"], 0.1);
	assert_eq!(readout["coordinates"].as_array().map(Vec::len), Some(2));
	Ok(())
}

#[test]
fn estimate_counts_each_lift_without_assembling_it() -> Result {
	let kvn = report("estimate --slabs 3")?;
	assert_eq!(kvn["allowances"]["slabs"], 3);
	assert_eq!(kvn["estimate"]["lift"], "kvn");
	// Four nodes on each of five axes, at two nodes of three slabs.
	assert_eq!(kvn["estimate"]["decimal"]["history_dimension"], "6144");
	let carleman = report("estimate --lift carleman --carleman-order 2 --slabs 3")?;
	assert_eq!(carleman["estimate"]["lift"], "carleman");
	// Five coordinates have 20 monomials of degree one or two.
	assert_eq!(
		carleman["estimate"]["representation"]["history_dimension"],
		"120"
	);
	for estimated in [kvn, carleman] {
		assert_eq!(estimated["quantum_execution"], false);
	}
	Ok(())
}

#[test]
fn resource_build_reports_the_costs_it_constructed() -> Result {
	let built = report(&format!("resource-build {SMALLEST} --inverse-plan"))?;
	assert_eq!(built["schema"], "quest-cfd-constructed-resources-v3");
	assert_eq!(built["quantum_execution"], false);
	assert_eq!(built["construction"]["history_dimension"], 8);
	let resources = &built["resources"];
	assert_eq!(resources["status"], "constructed-resources-counted");
	assert_eq!(resources["history_dimension"], 8);
	assert!(resources["inverse_rejection"].is_null());
	let inverse = &resources["inverse"];
	// A plan of degree d has d + 1 phases.
	assert!(
		inverse["degree"]
			.as_u64()
			.zip(inverse["phases"].as_u64())
			.is_some_and(|(degree, phases)| degree > 0 && phases == degree + 1)
	);
	Ok(())
}

#[test]
fn a_lifted_reference_stands_beside_the_physical_one_with_its_own_errors() -> Result {
	for (arguments, readout, errors) in [
		(
			"reference --lift kvn",
			"ensemble",
			["coordinate_means", "mean_energy"],
		),
		(
			"reference --case burgers --lift carleman --carleman-order 2 --dt 0.01 --steps 10",
			"moments",
			["coordinates", "energy"],
		),
	] {
		let report = report(arguments)?;
		assert_eq!(report["status"], "classical-reference-executed");
		let comparison = &report["lifted_reference"]["comparison"];
		assert_eq!(comparison["lifted"]["readout"], readout);
		assert_eq!(comparison["error"]["readout"], readout);
		for error in errors {
			assert!(
				comparison["error"][error]
					.as_f64()
					.is_some_and(|error| error >= 0.),
				"{arguments}: {comparison}"
			);
		}
	}
	Ok(())
}
