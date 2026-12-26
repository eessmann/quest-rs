//! Keep this test in its own binary. A fresh process makes the program and
//! snapshot IDs repeatable even under the parallel Cargo test harness.
use googletest::prelude::*;
use quest_compile::{
	ArtifactLimits, Constructed, Executable, Program, language::semantic::template,
};
use serde_json::{Value, json};

const SAVED_PROGRAM: &str = concat!(
	env!("CARGO_MANIFEST_DIR"),
	"/tests/fixtures/saved-program.json"
);

#[gtest]
fn saved_program_loads_and_matches_the_current_storage_layout() -> Result<()> {
	let source =
		Program::<Constructed>::parse("qubit q; bit c; h q; c = measure q;", "sample.qasm")?;
	let template: Value = serde_json::from_str(&template::encode(source.typed())?)?;
	let program = source.verify()?.compile()?;
	let limits = ArtifactLimits::default();
	let encoded = program.export_compiled(limits)?;
	if std::env::var("QUEST_REGENERATE_SAVED_PROGRAM").as_deref() == Ok("1") {
		regenerate(&encoded)?;
	}
	let saved = std::fs::read_to_string(SAVED_PROGRAM)?;
	expect_true!(
		encoded == saved,
		"Stored program changed. Raise STORAGE_VERSION and regenerate the example as described in the quest-compile README."
	);

	// A template stores the same syntax and SSA under its own field names.
	// Derive its expected layout from the saved example, independently of its decoder.
	let envelope: Value = serde_json::from_str(&saved)?;
	let payload: Value = serde_json::from_str(envelope["payload"].as_str().or_fail()?)?;
	let expected = json!({
		"version": envelope["version"],
		"syntax": payload["source"],
		"program": payload["program"],
	});
	expect_true!(
		template == expected,
		"Stored macro template changed. Raise STORAGE_VERSION, update the expected layout and regenerate the example."
	);

	let loaded = Program::<Executable>::load_compiled(&saved, limits)?;
	expect_eq!(loaded.syntax(), program.syntax());
	Ok(())
}

fn regenerate(encoded: &str) -> Result<()> {
	// The old payload need not be readable by today's compiler.
	#[derive(serde::Deserialize)]
	struct Header {
		version: u32,
	}

	if std::fs::exists(SAVED_PROGRAM)? {
		let saved = std::fs::read_to_string(SAVED_PROGRAM)?;
		if saved == encoded {
			return Ok(());
		}
		let previous: Header = serde_json::from_str(&saved)?;
		let current: Header = serde_json::from_str(encoded)?;
		verify_that!(current.version, gt(previous.version))?;
	}
	std::fs::write(SAVED_PROGRAM, encoded)?;
	Ok(())
}
