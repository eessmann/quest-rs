#![cfg(feature = "templates")]
use googletest::prelude::*;
use quest_language::{
	SourceId, SourceSnapshot,
	semantic::{self, CompileLimits, template},
	syntax,
};

#[gtest]
fn template_reuses_checked_graph_and_rejects_mutated_effects() -> Result<()> {
	let source = SourceSnapshot::new(
		SourceId::new(1),
		"template",
		"qubit q; bit c; c = measure q; if (bool(c)) { x q; }",
	);
	let module = semantic::admit(syntax::parse_source(&source)?, CompileLimits::default())?;
	let encoded = template::encode(&module)?;
	let loaded = template::load(&encoded, CompileLimits::default())?;
	expect_eq!(loaded.syntax(), module.syntax());
	let tampered = encoded.replace("\"effect\":\"Observe\"", "\"effect\":\"Pure\"");
	expect_true!(template::load(&tampered, CompileLimits::default()).is_err());
	Ok(())
}

#[gtest]
fn serialized_scalar_cannot_bypass_checked_widths_and_payloads() {
	use quest_language::classical::ScalarValue;
	expect_true!(
		serde_json::from_str::<ScalarValue>(r#"{"ty":{"Int":0},"data":{"Bits":0}}"#).is_err()
	);
	expect_true!(
		serde_json::from_str::<ScalarValue>(r#"{"ty":{"Int":2},"data":{"Bits":7}}"#).is_err()
	);
	expect_true!(
		serde_json::from_str::<ScalarValue>(r#"{"ty":"Bool","data":{"Bits":1}}"#).is_err()
	);
}

#[gtest]
fn previous_template_version_is_rejected_without_legacy_decode() -> Result<()> {
	let source = SourceSnapshot::new(SourceId::new(2), "template", "qubit q; h q;");
	let module = semantic::admit(syntax::parse_source(&source)?, CompileLimits::default())?;
	let encoded = template::encode(&module)?;
	let mut value: serde_json::Value = serde_json::from_str(&encoded)?;
	let current = value["version"].as_u64().or_fail()?;
	value["version"] = 2.into();
	let error = template::load(&serde_json::to_string(&value)?, CompileLimits::default())
		.err()
		.or_fail()?;
	let message = error.to_string();
	expect_that!(message, contains_substring("found version 2"));
	expect_that!(
		message,
		contains_substring(format!("need version {current}"))
	);
	expect_that!(message, contains_substring("rebuild from source"));
	Ok(())
}

#[gtest]
fn outdated_template_reports_the_version_even_when_its_ssa_no_longer_decodes() -> Result<()> {
	let old = r#"{"program":{"old_layout":[]},"version":2}"#;
	let error = template::load(old, CompileLimits::default())
		.err()
		.or_fail()?;
	expect_that!(error.to_string(), contains_substring("found version 2"));
	Ok(())
}
