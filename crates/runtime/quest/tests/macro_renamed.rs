//! Verify `circuit!` and `circuit_file!` expand, prepare, and execute cleanly
//! through a renamed `quest-rs` dependency with no direct compiler dependency.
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
	fn new(base: &Path, prefix: &str) -> std::io::Result<Self> {
		let id = COUNTER.fetch_add(1, Ordering::Relaxed);
		let path = base.join(format!("{prefix}-{}-{id}", std::process::id()));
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
fn circuit_and_circuit_file_expand_and_run_through_renamed_runtime_dependency() -> Result<()> {
	let workspace_root = Path::new(env!("CARGO_MANIFEST_DIR"))
		.parent()
		.and_then(Path::parent)
		.and_then(Path::parent)
		.ok_or_else(|| std::io::Error::other("workspace root"))?;
	let quest_crate = workspace_root.join("crates/runtime/quest");
	let build_crate = workspace_root.join("crates/runtime/quest-build");
	let lock_src = workspace_root.join("Cargo.lock");
	let base_target = std::env::var_os("CARGO_TARGET_DIR")
		.map_or_else(|| workspace_root.join("target"), PathBuf::from);
	let temp = TempDir::new(&base_target, "renamed-runtime-macro-src")?;
	let dir = temp.path();
	fs::create_dir_all(dir.join("src"))?;
	fs::create_dir_all(dir.join("fixtures"))?;
	fs::write(
		dir.join("Cargo.toml"),
		format!(
			r#"[package]
name = "renamed-runtime-macro-consumer"
version = "0.1.0"
edition = "2024"

[workspace]

[dependencies]
runtime_alias = {{ package = "quest-rs", path = {quest_crate:?} }}

[build-dependencies]
quest-build = {{ path = {build_crate:?} }}
"#
		),
	)?;
	fs::write(
		dir.join("build.rs"),
		"fn main() -> quest_build::Result<()> {\n\tquest_build::emit_native_capabilities()\n}\n",
	)?;
	fs::copy(lock_src, dir.join("Cargo.lock"))?;
	fs::write(
		dir.join("fixtures/renamed.qasm"),
		"qubit[2] q;\nh q[0];\ncx q[0], q[1];\n",
	)?;
	fs::write(
		dir.join("src/main.rs"),
		r#"fn main() -> Result<(), Box<dyn std::error::Error>> {
	let mut oracle_builder = runtime_alias::QuantumRegionBuilder::new(1, 0)?;
	oracle_builder.gate(runtime_alias::Gate::H, &[oracle_builder.qubit(0)?], &[])?;
	let region = oracle_builder.finish()?;
	let pulse = runtime_alias::Routine::<runtime_alias::Unitary>::from_region(
		&region, Default::default(),
	)?;
	let __arguments = runtime_alias::Angle::pi(1, 4)?;
	let mut visits = Vec::new();
	let bound = runtime_alias::__macro_support::invoke! {
		include "../fixtures/renamed.qasm";
		routine step[1] = ${{ visits.push(1); pulse }};
		gate oracle(t) a { rz(t) a; step a; }
		inv @ oracle(${{ visits.push(2); __arguments.clone() }}) q[1];
	}?;
	assert_eq!(visits, [1, 2]);
	assert!(bound.verified().runnable().is_some());
	assert_eq!(bound.verified().captures().exact.get(&0), Some(&__arguments));
	assert!(bound.sources().iter().any(|src| src.name().ends_with("renamed.qasm")));
	assert!(bound.locations().iter().any(|loc| loc.file.ends_with("main.rs")));

	let fragment = runtime_alias::OracleFragment::from_program(
		region.bind(&[])?,
		0.0,
		runtime_alias::MatrixPolicy::default(),
	)?;

	let exact = runtime_alias::Angle::pi(1, 4)?;
	let inline = runtime_alias::circuit! {
		oracle my_oracle[1] = ${fragment};
		qubit q;
		rz(${exact}) q;
		rx(${0.25_f64}) q;
		my_oracle q;
	}?;
	let inline_plan = inline.verify()?.compile()?;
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

	let from_file = runtime_alias::circuit_file!("../fixtures/renamed.qasm")?;
	let file_plan = from_file.verify()?.compile()?;
	assert_eq!(file_plan.num_qubits(), 2);
	assert!(
		file_plan
			.sources()
			.iter()
			.any(|src| src.name().ends_with("renamed.qasm")),
		"expected renamed.qasm source snapshot"
	);

	let env = runtime_alias::Environment::builder().build()?;
	let mut inline_prog = env.prepare(inline_plan)?;
	let mut q1 = env.state_vector(runtime_alias::QubitCount::new(1)?)?;
	q1.init_zero()?;
	inline_prog.run(&mut q1, &runtime_alias::RunInputs::default())?;
	let amps1 = q1.amplitudes(0, 2)?;
	let norm1: f64 = amps1.iter().map(|a| a.norm_sqr()).sum();
	assert!((norm1 - 1.0).abs() < 1e-12, "inline norm={norm1}");

	let mut file_prog = env.prepare(file_plan)?;
	let mut q2 = env.state_vector(runtime_alias::QubitCount::new(2)?)?;
	q2.init_zero()?;
	file_prog.run(&mut q2, &runtime_alias::RunInputs::default())?;
	let amps2 = q2.amplitudes(0, 4)?;
	let bell_00 = amps2.first().copied().ok_or("missing amp 0")?.norm_sqr();
	let bell_11 = amps2.get(3).copied().ok_or("missing amp 3")?.norm_sqr();
	assert!((bell_00 - 0.5).abs() < 1e-12, "bell_00={bell_00}");
	assert!((bell_11 - 0.5).abs() < 1e-12, "bell_11={bell_11}");
	Ok(())
}
"#,
	)?;

	let target_dir = base_target.join("renamed-runtime-macro-consumer");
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
		"renamed runtime macro consumer failed:\nstdout:\n{}\nstderr:\n{}",
		String::from_utf8_lossy(&output.stdout),
		String::from_utf8_lossy(&output.stderr)
	);
	Ok(())
}
