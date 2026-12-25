//! Diagnostic receipt. Passing a probe is narrower than a downstream build.
use crate::generate::DynError;
use serde::Serialize;
use serde_json::{Value, json};
use std::{
	env,
	path::{Path, PathBuf},
};

#[derive(Serialize)]
struct DiagnosticStage {
	stage: &'static str,
	status: &'static str,
	details: Value,
}

#[derive(Serialize)]
struct Receipt {
	schema_version: u32,
	stages: Vec<DiagnosticStage>,
}

/// Version 2 reports the parser argument list in place of the raw header
/// context, and selector values from the captured native context.
const SCHEMA_VERSION: u32 = 2;

fn build_receipt() -> Result<(Receipt, Redactor), DynError> {
	let workspace = crate::generate::find_workspace_root()?;
	let work = crate::tooling::native_work_directory(&workspace, "xtask-native-doctor-")?;
	let mut receipt = Receipt {
		schema_version: SCHEMA_VERSION,
		stages: Vec::new(),
	};
	let mut redactor = Redactor::from_environment(&workspace, work.path());
	let context = quest_build::NativeBuildContext::for_tooling(work.path(), None);
	match &context {
		Ok(context) => {
			receipt.passed(
				"native_context",
				json!({"host": context.host(), "target": context.target(), "profile": context.profile()}),
			);
			match context.discover() {
				Ok(package) => {
					redactor.add(package.prefix(), "$QUEST_PREFIX");
					receipt.passed("native_discovery", json!({
						"version": package.version(),
						"prefix": package.prefix(),
						"library": package.library(),
						"compiler": {"invocation": package.compiler_invocation(), "arguments": package.compiler_arguments(), "identity": package.compiler(), "id": package.compiler_id(), "version": package.compiler_version()},
						"capabilities": {"mpi": package.mpi_enabled(), "subcommunicators": package.subcommunicators_enabled(), "openmp": package.openmp_enabled(), "gpu": package.gpu_enabled(), "cuquantum": package.cuquantum_enabled()},
						"parser_arguments": package.parser_arguments(),
						"runtime_library_dirs": package.runtime_library_dirs(),
						"evidence": "CMake imported target and compiled ABI admission; consumer runtime not checked"
					}));
					match crate::generate::clang::parser_diagnostics(&package) {
						Ok(details) => receipt.passed("binding_parser", details),
						Err(error) => receipt.failed("binding_parser", error.to_string()),
					}
				}
				Err(error) => {
					receipt.failed("native_discovery", error.to_string());
					receipt.skipped("binding_parser", "native discovery failed");
				}
			}
		}
		Err(error) => {
			receipt.failed("native_context", error.to_string());
			receipt.skipped("native_discovery", "native context is invalid");
			receipt.skipped("binding_parser", "native context is invalid");
		}
	}
	for (stage, kind) in [("mpi_selection", "mpi"), ("serial_hdf5_selection", "hdf5")] {
		match probe(kind, context.as_ref().ok()) {
			Ok(details) => receipt.passed(stage, details),
			Err(error) => receipt.failed(stage, error.to_string()),
		}
	}
	match &context {
		Ok(context) => receipt.passed("selectors", selections(context)),
		Err(_) => receipt.skipped("selectors", "native context is invalid"),
	}
	Ok((receipt, redactor))
}

pub fn run(json_output: bool) -> Result<(), DynError> {
	let (receipt, redactor) = match build_receipt() {
		Ok(result) => result,
		Err(error) => {
			let mut receipt = Receipt {
				schema_version: SCHEMA_VERSION,
				stages: Vec::new(),
			};
			receipt.failed("tooling_context", error.to_string());
			(
				receipt,
				Redactor::from_environment(Path::new("."), Path::new(".")),
			)
		}
	};
	let failed = receipt.stages.iter().any(|stage| stage.status == "failed");
	let value = redactor.redact(serde_json::to_value(receipt)?);
	if json_output {
		println!("{}", serde_json::to_string_pretty(&value)?);
	} else {
		for stage in value
			.get("stages")
			.and_then(Value::as_array)
			.ok_or("invalid receipt")?
		{
			println!(
				"{}: {}\n{}",
				stage
					.get("stage")
					.and_then(Value::as_str)
					.unwrap_or_default(),
				stage
					.get("status")
					.and_then(Value::as_str)
					.unwrap_or_default(),
				serde_json::to_string_pretty(stage.get("details").ok_or("missing stage details")?)?
			);
		}
	}
	if failed {
		Err("native-doctor found failed stages; inspect the receipt".into())
	} else {
		Ok(())
	}
}

const PROBE_MARKER: &str = "quest-native-doctor-result:";

// Some dependency probes emit Cargo directives even outside a build script.
// A child process keeps those diagnostics out of the public JSON document.
fn probe(kind: &str, context: Option<&quest_build::NativeBuildContext>) -> Result<Value, DynError> {
	let program = env::current_exe()?;
	let mut command = context.map_or_else(
		|| std::process::Command::new(&program),
		|context| context.command(&program),
	);
	let output = command.args(["__native-doctor-probe", kind]).output()?;
	if !output.status.success() {
		return Err(format!(
			"{kind} probe failed: {}",
			String::from_utf8_lossy(&output.stderr)
		)
		.into());
	}
	parse_probe_output(&output.stdout)
}

fn parse_probe_output(output: &[u8]) -> Result<Value, DynError> {
	let text = std::str::from_utf8(output)?;
	let mut results = text
		.lines()
		.filter_map(|line| line.strip_prefix(PROBE_MARKER));
	let value: Value = serde_json::from_str(results.next().ok_or("probe result missing")?)?;
	if results.next().is_some() {
		return Err("ambiguous doctor probe results".into());
	}
	if let Some(error) = value.get("error").and_then(Value::as_str) {
		return Err(error.to_owned().into());
	}
	value
		.get("ok")
		.cloned()
		.ok_or_else(|| "invalid doctor probe result".into())
}

pub fn probe_worker(kind: &str) -> Result<(), DynError> {
	let result = match kind {
		"mpi" => quest_build::probe_rsmpi().map(|selection| {
			let source = match selection.source() {
				quest_build::MpiSource::PkgConfig(package) => json!({"kind": "pkg_config", "package": package}),
				quest_build::MpiSource::CrayPkgConfig(package) => json!({"kind": "cray_pkg_config", "package": package}),
				quest_build::MpiSource::CompilerWrapper(wrapper) => json!({"kind": "compiler_wrapper", "wrapper": wrapper}),
				quest_build::MpiSource::FallbackPkgConfig => json!({"kind": "fallback_pkg_config"}),
			};
			json!({"source": source, "wrapper": selection.wrapper(), "include_dirs": selection.include_dirs(), "library_dirs": selection.library_dirs(), "libraries": selection.libraries(), "version": selection.version(), "evidence": "rsmpi discovery recipe; Cargo MPI builds additionally verify the loaded library and ABI against QuEST"})
		}),
		"hdf5" => quest_build::discover_serial_hdf5().map(|selection| json!({
			"source": selection.source(), "header": selection.header(), "include_dirs": selection.include_dirs(),
			"library_dirs": selection.library_dirs(), "version": selection.version(),
			"evidence": "HDF5 discovery and serial header admission; hdf5-metno-sys additionally verifies header/library runtime version agreement during normal builds"
		})),
		_ => return Err(format!("unknown native doctor probe: {kind}").into()),
	};
	let value = match result {
		Ok(value) => json!({"ok": value}),
		Err(error) => json!({"error": error.to_string()}),
	};
	println!("{PROBE_MARKER}{}", serde_json::to_string(&value)?);
	Ok(())
}

/// The binding parser's own selectors; each discovery's list is quest-build's.
const PARSER_SELECTORS: &[&str] = &["LIBCLANG_PATH", "CLANG"];

/// Every selector's value in the captured context, never the live environment.
fn selections(context: &quest_build::NativeBuildContext) -> Value {
	let report = |selections: Vec<(String, Option<&std::ffi::OsStr>)>| {
		Value::Object(
			selections
				.into_iter()
				.map(|(name, value)| {
					let value = value.map_or(Value::Null, |value| {
						Value::String(value.to_string_lossy().into_owned())
					});
					(name, value)
				})
				.collect(),
		)
	};
	let parser = PARSER_SELECTORS
		.iter()
		.map(|name| ((*name).to_owned(), context.value(name)))
		.collect();
	let loader = context
		.request()
		.environment
		.into_keys()
		.filter_map(|name| name.into_string().ok())
		.filter(|name| name.starts_with("LD_") || name.starts_with("DYLD_"))
		.collect::<Vec<_>>();
	json!({
		"quest": report(quest_build::Selectors::quest_cmake(context.target()).selections(context)),
		"mpi": report(quest_build::Selectors::rsmpi_mpi().selections(context)),
		"hdf5": report(quest_build::Selectors::serial_hdf5().selections(context)),
		"parser": report(parser),
		"loader_environment": loader,
		"mpi_parser_requirement": "Ordinary rsmpi builds use bindgen and require libclang; binding regeneration also requires a matching clang driver."
	})
}

impl Receipt {
	fn skipped(&mut self, stage: &'static str, reason: &'static str) {
		self.stages.push(DiagnosticStage {
			stage,
			status: "skipped",
			details: json!({"reason": reason}),
		});
	}
	fn passed(&mut self, stage: &'static str, details: Value) {
		self.stages.push(DiagnosticStage {
			stage,
			status: "passed",
			details,
		});
	}
	fn failed(&mut self, stage: &'static str, error: String) {
		self.stages.push(DiagnosticStage {
			stage,
			status: "failed",
			details: json!({"error": Value::String(error)}),
		});
	}
}

#[derive(Default)]
struct Redactor {
	prefixes: Vec<(String, String)>,
}
impl Redactor {
	fn from_environment(workspace: &Path, work: &Path) -> Self {
		let mut result = Self::default();
		for (variable, label) in [
			("HOME", "$HOME"),
			("CARGO_TARGET_DIR", "$CARGO_TARGET_DIR"),
			("HDF5_DIR", "$HDF5_PREFIX"),
			("CRAY_MPICH_DIR", "$MPI_PREFIX"),
			("QUEST_ROOT", "$QUEST_PREFIX"),
		] {
			if let Some(value) = env::var_os(variable) {
				result.add(&PathBuf::from(value), label);
			}
		}
		result.add(workspace, "$WORKSPACE");
		result.add(work, "$PROBE_DIR");
		result
	}
	fn add(&mut self, path: &Path, label: &str) {
		for path in std::iter::once(path.to_owned()).chain(path.canonicalize().ok()) {
			if path.is_absolute() && path.parent().is_some() {
				self.prefixes
					.push((path.to_string_lossy().into_owned(), label.into()));
			}
		}
		self.prefixes
			.sort_by_key(|(prefix, _)| std::cmp::Reverse(prefix.len()));
	}
	fn redact(&self, value: Value) -> Value {
		match value {
			Value::String(mut text) => {
				for (prefix, label) in &self.prefixes {
					let mut parts = text.split(prefix);
					let mut replaced = parts.next().unwrap_or_default().to_owned();
					for suffix in parts {
						// Preserve other user names which merely share a prefix.
						let boundary = suffix.chars().next().is_none_or(|next| {
							next == '/'
								|| next.is_whitespace()
								|| matches!(next, ':' | ';' | ',' | '\'' | '"' | ')' | ']')
						});
						replaced.push_str(if boundary { label } else { prefix });
						replaced.push_str(suffix);
					}
					text = replaced;
				}
				Value::String(text)
			}
			Value::Array(values) => {
				Value::Array(values.into_iter().map(|value| self.redact(value)).collect())
			}
			Value::Object(values) => Value::Object(
				values
					.into_iter()
					.map(|(key, value)| (key, self.redact(value)))
					.collect(),
			),
			other => other,
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use googletest::prelude::*;
	#[gtest]
	fn probe_receipt_ignores_cargo_directives_and_preserves_failures() -> googletest::Result<()> {
		let value = parse_probe_output(b"cargo:rerun-if-env-changed=MPICC\nquest-native-doctor-result:{\"ok\":{\"libraries\":[\"mpi\"]}}\n").or_fail()?;
		expect_eq!(value["libraries"][0], "mpi");
		let error =
			parse_probe_output(b"quest-native-doctor-result:{\"error\":\"ABI mismatch\"}\n")
				.expect_err("failed probe must remain a failure");
		expect_that!(error.to_string(), contains_substring("ABI mismatch"));
		expect_true!(parse_probe_output(b"cargo:rerun-if-env-changed=MPICC\n").is_err());
		Ok(())
	}

	#[gtest]
	fn selections_report_the_edited_context_not_the_live_environment() -> googletest::Result<()> {
		let fixture = tempfile::tempdir().or_fail()?;
		let mut request =
			quest_build::NativeBuildContext::for_tooling(fixture.path(), None)?.request();
		for (name, value) in [
			("CMAKE_PREFIX_PATH", "/edited prefix"),
			("CRAY_EDITED_FIXTURE", "cray"),
			("MPICC", "/edited/mpicc"),
			("HDF5_DIR", "/edited/hdf5"),
			("CLANG", "/edited/clang"),
			("LD_DEBUG", "libs"),
		] {
			request.environment.insert(name.into(), value.into());
		}
		request
			.environment
			.remove(std::ffi::OsStr::new("QUEST_ROOT"));
		let context = request.capture()?;
		let value = selections(&context);
		expect_eq!(value["quest"]["CMAKE_PREFIX_PATH"], "/edited prefix");
		expect_eq!(value["quest"]["CRAY_EDITED_FIXTURE"], "cray");
		expect_eq!(value["quest"]["QUEST_ROOT"], Value::Null);
		expect_eq!(value["mpi"]["MPICC"], "/edited/mpicc");
		expect_eq!(value["hdf5"]["HDF5_DIR"], "/edited/hdf5");
		expect_eq!(value["parser"]["CLANG"], "/edited/clang");
		expect_true!(
			value["loader_environment"]
				.as_array()
				.is_some_and(|names| names.contains(&json!("LD_DEBUG")))
		);
		Ok(())
	}

	#[gtest]
	fn receipt_redacts_nested_personal_paths_and_diagnostics() {
		let mut redactor = Redactor::default();
		redactor.add(Path::new("/private/home/alice"), "$HOME");
		redactor.add(Path::new("/private/home/alice/project"), "$WORKSPACE");
		let value = redactor.redact(json!({"args": ["-I/private/home/alice/project/include"], "error": "failed /private/home/alice/sdk/compiler", "similar": "/private/home/alice2/file"}));
		expect_eq!(value["args"][0], "-I$WORKSPACE/include");
		expect_eq!(value["error"], "failed $HOME/sdk/compiler");
		expect_eq!(value["similar"], "/private/home/alice2/file");
	}
}
