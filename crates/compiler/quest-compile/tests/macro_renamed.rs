#![cfg(feature = "macros")]
//! Verify `circuit!` and `circuit_file!` expand cleanly through a renamed `quest-compile` dependency.
use googletest::{Result, prelude::*};
use std::{
	fs,
	path::{Path, PathBuf},
	process::Command,
	sync::atomic::{AtomicU64, Ordering},
};

static COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);
impl TempDir {
	fn new(prefix: &str) -> std::io::Result<Self> {
		let id = COUNTER.fetch_add(1, Ordering::Relaxed);
		let path = std::env::temp_dir().join(format!("{prefix}-{}-{id}", std::process::id()));
		if path.exists() {
			fs::remove_dir_all(&path)?;
		}
		fs::create_dir_all(&path)?;
		Ok(Self(path))
	}
	fn path(&self) -> &Path {
		&self.0
	}
}
impl Drop for TempDir {
	fn drop(&mut self) {
		let _ = fs::remove_dir_all(&self.0);
	}
}

#[gtest]
fn circuit_and_circuit_file_expand_through_renamed_compiler_dependency() -> Result<()> {
	let workspace_root = Path::new(env!("CARGO_MANIFEST_DIR"))
		.parent()
		.and_then(Path::parent)
		.and_then(Path::parent)
		.ok_or_else(|| std::io::Error::other("workspace root"))?;
	let compile_crate = workspace_root.join("crates/compiler/quest-compile");
	let lock_src = workspace_root.join("Cargo.lock");
	let temp = TempDir::new("quest-compile-renamed-macro")?;
	let dir = temp.path();
	fs::create_dir_all(dir.join("src"))?;
	fs::create_dir_all(dir.join("fixtures"))?;
	fs::write(
		dir.join("Cargo.toml"),
		format!(
			r#"[package]
name = "renamed-macro-consumer"
version = "0.1.0"
edition = "2024"

[dependencies]
compiler_alias = {{ package = "quest-compile", path = {compile_crate:?}, default-features = false, features = ["macros"] }}
"#
		),
	)?;
	fs::copy(lock_src, dir.join("Cargo.lock"))?;
	fs::write(
		dir.join("fixtures/renamed.qasm"),
		"qubit[2] q;\nh q[0];\ncx q[0], q[1];\n",
	)?;
	fs::write(
		dir.join("fixtures/rotations.inc"),
		"include \"stdgates.inc\";\ngate oracle(t) a { rz(1.0 / t) a; }\n",
	)?;
	fs::write(
		dir.join("src/main.rs"),
		r#"use compiler_alias::language::{classical::ValueError, vm::{self, direct}};
use std::io;

struct NoEffects;
impl vm::QuantumBackend for NoEffects {
	type Error = io::Error;
	fn apply_gate(&mut self, _: vm::GateRequest<'_>) -> io::Result<()> {
		Err(io::Error::other("gate dispatched before binding failed"))
	}
	fn measure(&mut self, _: usize) -> io::Result<bool> { Err(io::Error::other("measure")) }
	fn reset(&mut self, _: usize) -> io::Result<()> { Err(io::Error::other("reset")) }
	fn barrier(&mut self, _: &[usize]) -> io::Result<()> { Err(io::Error::other("barrier")) }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
	let mut oracle_builder = compiler_alias::QuantumRegionBuilder::new(1, 0)?;
	oracle_builder.gate(compiler_alias::Gate::H, &[oracle_builder.qubit(0)?], &[])?;
	let region = oracle_builder.finish()?;
	let step = compiler_alias::Routine::<compiler_alias::Unitary>::from_region(
		&region, Default::default(),
	)?;
	let __arguments = 0.0_f64;
	let bound = compiler_alias::__macro_support::invoke! {
		include "../fixtures/rotations.inc";
		routine pulse[1] = ${step};
		gate wrap(t) a { oracle(t) a; pulse a; }
		qubit q;
		inv @ wrap(${__arguments}) q;
	}?;
	assert_eq!(bound.verified().captures().scalars.len(), 1);
	assert!(bound.locations().iter().any(|loc| loc.file.ends_with("main.rs")));
	assert!(bound.sources().iter().any(|src| src.name().ends_with("stdgates.inc")));
	let entry = bound.verified().runnable().ok_or("missing entry")?;
	let inputs = vm::RunInputs::default();
	let limits = vm::InterpreterLimits::default();
	let prepared = direct::prepared::prepare_dispatch(entry, limits)?;
	// The adjoint would dispatch pulse first. Bind the whole call before any effect.
	for result in [
		direct::run(entry, &mut NoEffects, &inputs, limits),
		direct::run_prepared(entry, &prepared, &mut NoEffects, &inputs, limits),
	] {
		let error = result.expect_err("zero denominator");
		assert!(matches!(error.cause, vm::RuntimeCause::Value(ValueError::DivisionByZero)));
		let diagnostic = bound.diagnostic(&error);
		diagnostic.validate_sources()?;
		let span = diagnostic.labels.first().ok_or("missing source")?.span;
		assert_eq!(diagnostic.sources.slice(span)?, "1.0");
		assert!(diagnostic.sources.get(span.source()).ok_or("missing file")?.name().ends_with("rotations.inc"));
	}

	let fragment = compiler_alias::OracleFragment::from_program(
		region.bind(&[])?,
		0.0,
		compiler_alias::MatrixPolicy::default(),
	)?;

	let exact = compiler_alias::Angle::pi(1, 4)?;
	let inline = compiler_alias::circuit! {
		oracle my_oracle[1] = ${fragment};
		qubit q;
		rz(${exact}) q;
		rx(${0.25_f64}) q;
		my_oracle q;
	}?;
	let inline_plan = inline.compile()?;
	assert_eq!(inline_plan.num_qubits(), 1);
	assert_eq!(inline_plan.oracle_captures().len(), 1);
	assert_eq!(inline_plan.exact_captures().len(), 1);
	assert!(
		inline_plan
			.locations()
			.iter()
			.any(|loc| loc.file.ends_with("main.rs")),
		"expected main.rs macro source location"
	);

	let from_file = compiler_alias::circuit_file!("../fixtures/renamed.qasm")?;
	let file_plan = from_file.compile()?;
	assert_eq!(file_plan.num_qubits(), 2);
	assert!(
		file_plan
			.sources()
			.iter()
			.any(|src| src.name().ends_with("renamed.qasm")),
		"expected renamed.qasm source snapshot"
	);
	Ok(())
}
"#,
	)?;

	let target_dir = std::env::var_os("CARGO_TARGET_DIR")
		.map_or_else(|| workspace_root.join("target"), PathBuf::from)
		.join("renamed-macro-consumer");
	let output = Command::new(env!("CARGO"))
		.args(["run", "--offline", "--quiet"])
		.arg("--manifest-path")
		.arg(dir.join("Cargo.toml"))
		.arg("--target-dir")
		.arg(&target_dir)
		.env("CARGO_BUILD_JOBS", "2")
		.output()?;
	expect_true!(
		output.status.success(),
		"renamed consumer failed:\nstdout:\n{}\nstderr:\n{}",
		String::from_utf8_lossy(&output.stdout),
		String::from_utf8_lossy(&output.stderr)
	);
	Ok(())
}
