#[cfg(any(target_os = "macos", test))]
use std::collections::BTreeSet;
use std::env;
use std::ffi::OsStr;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use crate::generate::DynError;

const EXECUTABLES: &[(&str, &str)] = &[
	("direct", "quest-consumer-direct"),
	("facade", "quest-consumer-facade"),
	("wrapped", "quest-consumer-wrapped"),
	("renamed", "quest-consumer-renamed"),
];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Backend {
	Cpu,
	Omp,
	Gpu,
}

impl Backend {
	const fn as_str(self) -> &'static str {
		match self {
			Self::Cpu => "cpu",
			Self::Omp => "omp",
			Self::Gpu => "gpu",
		}
	}
}

pub fn parse_backends(value: &str) -> Result<Vec<Backend>, DynError> {
	let mut backends = Vec::new();
	for name in value.split(',') {
		let backend = match name {
			"cpu" => Backend::Cpu,
			"omp" => Backend::Omp,
			"gpu" => Backend::Gpu,
			_ => return Err(format!("unknown or empty native backend: {name:?}").into()),
		};
		if backends.contains(&backend) {
			return Err(format!("duplicate native backend: {name}").into());
		}
		backends.push(backend);
	}
	Ok(backends)
}

pub fn run(
	requested_work_dir: Option<PathBuf>,
	backends: &[Backend],
	loader_isolated: bool,
) -> Result<(), DynError> {
	let repository = crate::generate::find_workspace_root()?;
	let work = prepare_work_directory(requested_work_dir)?;
	let context =
		quest_build::NativeBuildContext::for_tooling(work.join("native-discovery"), None)?;
	let package = context.discover()?;
	let toolchain = read_toolchain(&repository.join("rust-toolchain.toml"))?;
	write_consumer_workspace(&repository, &work, &toolchain)?;

	let manifest = work.join("Cargo.toml");
	let target = work.join("target");
	lock_consumer_dependencies(
		cargo_command(&context, |cargo| package.rediscovery_command(cargo), &work),
		&repository,
		&work,
	)?;

	let mut build = cargo_command(&context, |cargo| package.rediscovery_command(cargo), &work);
	build
		.args([
			"build",
			"--workspace",
			"--locked",
			"--offline",
			"--manifest-path",
		])
		.arg(&manifest)
		.arg("--target-dir")
		.arg(&target);
	run_logged(&mut build, &work.join("build.log"), "consumer build")?;
	check_only_quest_sys_discovers(&target)?;

	check_executables(&work, &target, &package, backends, loader_isolated)?;

	println!(
		"Checked QuEST {} from {} with {}.",
		package.version(),
		package.prefix().display(),
		package.compiler().display()
	);
	println!(
		"Preserved consumer fixture and evidence: {}",
		work.display()
	);
	Ok(())
}

fn check_executables(
	work: &Path,
	target: &Path,
	package: &quest_build::NativePackage,
	backends: &[Backend],
	loader_isolated: bool,
) -> Result<(), DynError> {
	#[cfg(not(target_os = "macos"))]
	let _ = package;
	for (fixture, binary) in EXECUTABLES {
		let executable = target.join("debug").join(binary);
		#[cfg(target_os = "linux")]
		if loader_isolated {
			inspect_elf(work, fixture, &executable)?;
		}
		for backend in backends {
			let kinds: &[&str] = if *fixture == "direct" {
				&["sv", "dm"]
			} else {
				&[""]
			};
			for kind in kinds {
				let mut execute = Command::new(&executable);
				execute.current_dir(work).arg(backend.as_str());
				if !kind.is_empty() {
					execute.arg(kind);
				}
				if loader_isolated {
					clean_loader_environment(&mut execute);
				}
				let case = if kind.is_empty() {
					format!("{fixture}-{}", backend.as_str())
				} else {
					format!("{fixture}-{}-{kind}", backend.as_str())
				};
				run_logged(
					&mut execute,
					&work.join(format!("{case}-run.log")),
					&format!("{case} consumer execution"),
				)?;
				println!(
					"{case}: numerical checks passed ({})",
					if loader_isolated {
						"loader-isolated"
					} else {
						"module environment"
					}
				);
			}
			if *fixture == "direct" {
				let mut modes = Command::new(target.join("debug/native-modes"));
				modes.current_dir(work).arg(backend.as_str());
				if loader_isolated {
					clean_loader_environment(&mut modes);
				}
				run_logged(
					&mut modes,
					&work.join(format!("direct-{}-modes-run.log", backend.as_str())),
					&format!("direct {} mode consumer execution", backend.as_str()),
				)?;
			}
		}
		#[cfg(target_os = "macos")]
		if loader_isolated {
			inspect_macho(
				work,
				fixture,
				&executable,
				package,
				backends
					.first()
					.copied()
					.ok_or("at least one native backend is required")?,
			)?;
		}
		#[cfg(target_os = "linux")]
		if loader_isolated {
			println!("{fixture}: RUNPATH and complete native closure passed (loader-isolated)");
		}
		#[cfg(target_os = "macos")]
		if loader_isolated {
			println!("{fixture}: LC_RPATH and installed native closure passed (loader-isolated)");
		}
	}

	Ok(())
}

fn prepare_work_directory(requested: Option<PathBuf>) -> Result<PathBuf, DynError> {
	let path = if let Some(requested) = requested {
		let path = if requested.is_absolute() {
			requested
		} else {
			env::current_dir()?.join(requested)
		};
		if path.try_exists()? {
			if !path.is_dir() {
				return Err(
					format!("consumer work path is not a directory: {}", path.display()).into(),
				);
			}
			if fs::read_dir(&path)?.next().transpose()?.is_some() {
				return Err(
					format!("consumer work directory must be empty: {}", path.display()).into(),
				);
			}
		} else {
			fs::create_dir_all(&path)?;
		}
		path
	} else {
		tempfile::Builder::new()
			.prefix("quest-native-consumers-")
			.tempdir()?
			.keep()
	};
	fs::create_dir_all(&path)?;
	Ok(path)
}

fn read_toolchain(path: &Path) -> Result<String, DynError> {
	let contents = fs::read_to_string(path)?;
	let document: ToolchainDocument = toml::from_str(&contents)?;
	Ok(document.toolchain.channel)
}

#[derive(serde::Deserialize, serde::Serialize)]
struct ToolchainDocument {
	toolchain: ToolchainSettings,
}

#[derive(serde::Deserialize, serde::Serialize)]
struct ToolchainSettings {
	channel: String,
	#[serde(skip_serializing_if = "Option::is_none")]
	profile: Option<String>,
}

#[derive(serde::Serialize)]
struct ConsumerManifest {
	#[serde(skip_serializing_if = "Option::is_none")]
	lints: Option<ConsumerLints>,
	#[serde(skip_serializing_if = "Option::is_none")]
	workspace: Option<ConsumerWorkspace>,
	#[serde(skip_serializing_if = "Option::is_none")]
	package: Option<ConsumerPackage>,
	#[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
	dependencies: std::collections::BTreeMap<String, ConsumerDependency>,
	#[serde(
		rename = "build-dependencies",
		skip_serializing_if = "std::collections::BTreeMap::is_empty"
	)]
	build_dependencies: std::collections::BTreeMap<String, ConsumerDependency>,
}

#[derive(serde::Serialize)]
struct ConsumerLints {
	rust: std::collections::BTreeMap<&'static str, &'static str>,
}

#[derive(serde::Serialize)]
struct ConsumerWorkspace {
	resolver: String,
	members: Vec<String>,
}

#[derive(serde::Serialize)]
struct ConsumerPackage {
	name: String,
	version: &'static str,
	edition: &'static str,
	publish: bool,
}

#[derive(Clone, serde::Serialize)]
struct ConsumerDependency {
	#[serde(skip_serializing_if = "Option::is_none")]
	package: Option<&'static str>,
	path: String,
}

fn consumer_dependency(
	path: &Path,
	package: Option<&'static str>,
) -> Result<ConsumerDependency, DynError> {
	Ok(ConsumerDependency {
		package,
		path: path
			.to_str()
			.ok_or_else(|| format!("Cargo dependency path is not UTF-8: {}", path.display()))?
			.to_owned(),
	})
}

fn write_toml(path: &Path, document: &impl serde::Serialize) -> Result<(), DynError> {
	write_file(path, &toml::to_string_pretty(document)?)
}

/// Cargo in the consumer workspace, started by `start` from the captured
/// context: the native package's rediscovery command. Cargo and its job count
/// are read from the captured context, never the live environment.
fn cargo_command(
	context: &quest_build::NativeBuildContext,
	start: impl FnOnce(&OsStr) -> Command,
	work: &Path,
) -> Command {
	let mut command = start(
		context
			.value("CARGO")
			.unwrap_or_else(|| OsStr::new("cargo")),
	);
	command.current_dir(work);
	if context.value("CARGO_BUILD_JOBS").is_none() {
		command.env("CARGO_BUILD_JOBS", "4");
	}
	command
}

/// Lock the consumer workspace to the repository's own dependency versions.
///
/// A fresh offline resolution rejects every version yanked upstream, even one
/// the repository lockfile still pins and Cargo has cached. Starting from that
/// lockfile keeps its pins: `cargo update --workspace` only adds the consumer
/// packages and drops what they do not use.
fn lock_consumer_dependencies(
	mut cargo: Command,
	repository: &Path,
	work: &Path,
) -> Result<(), DynError> {
	// Write the contents: copying a read-only checkout would keep its mode.
	write_file(
		&work.join("Cargo.lock"),
		&fs::read_to_string(repository.join("Cargo.lock"))?,
	)?;
	cargo
		.args(["update", "--workspace", "--offline", "--manifest-path"])
		.arg(work.join("Cargo.toml"));
	run_logged(
		&mut cargo,
		&work.join("lock.log"),
		"consumer dependency locking",
	)
}

fn write_consumer_workspace(
	repository: &Path,
	work: &Path,
	toolchain: &str,
) -> Result<(), DynError> {
	let repository = repository.canonicalize()?;
	let quest = repository.join("crates/runtime/quest");
	let quest_sys = repository.join("crates/runtime/quest-sys");
	let quest_build = repository.join("crates/runtime/quest-build");
	write_toml(
		&work.join("Cargo.toml"),
		&ConsumerManifest {
			lints: None,
			workspace: Some(ConsumerWorkspace {
				resolver: "3".to_owned(),
				members: ["direct", "facade", "wrapper", "wrapped", "renamed"]
					.map(str::to_owned)
					.to_vec(),
			}),
			package: None,
			dependencies: std::collections::BTreeMap::new(),
			build_dependencies: std::collections::BTreeMap::new(),
		},
	)?;
	write_toml(
		&work.join("rust-toolchain.toml"),
		&ToolchainDocument {
			toolchain: ToolchainSettings {
				channel: toolchain.to_owned(),
				profile: Some("minimal".to_owned()),
			},
		},
	)?;

	write_consumer_packages(work, &quest, &quest_sys, &quest_build)?;

	let direct = fs::read_to_string(
		repository.join("docs/verification/fixtures/optimization-roadmap/native_deployment.rs"),
	)?;
	let anchor = "    drop(register);\n";
	if direct.matches(anchor).count() != 1 {
		return Err("native deployment fixture no longer has its expected register cleanup".into());
	}
	let direct = direct.replace(anchor, &format!("{DIRECT_CLONE_CHECK}{anchor}"));
	let direct = direct.replace(
        "    quest_sys::init_custom_quest_env(distributed, gpu, threads)?;\n",
        "    quest_sys::init_custom_quest_env(distributed, gpu, threads)?;\n    println!(\"cuquantum={}\", quest_sys::get_quest_env()?.is_cu_quantum_enabled);\n",
    );
	write_file(&work.join("direct/src/main.rs"), &direct)?;
	let native_modes = fs::read_to_string(
		repository.join("docs/verification/fixtures/consolidation/native_modes.rs"),
	)?;
	let native_modes = native_modes.replace(
        "    assert_eq!(environment.is_gpu_accelerated, gpu);\n",
        "    println!(\"cuquantum={}\", environment.is_cu_quantum_enabled);\n    assert_eq!(environment.is_gpu_accelerated, gpu);\n",
    );
	write_file(&work.join("direct/src/bin/native-modes.rs"), &native_modes)?;
	write_file(&work.join("facade/src/main.rs"), &facade_source("quest"))?;
	write_file(
		&work.join("wrapper/src/lib.rs"),
		&facade_library_source("quest"),
	)?;
	write_file(
		&work.join("wrapped/src/main.rs"),
		"fn main() -> Result<(), Box<dyn std::error::Error>> { quest_consumer_wrapper::run() }\n",
	)?;
	write_file(&work.join("renamed/src/main.rs"), &facade_source("quantum"))?;
	Ok(())
}

/// One package per consumer shape. Each final-target package reads the
/// capability relay through its own direct dependency.
fn write_consumer_packages(
	work: &Path,
	quest: &Path,
	quest_sys: &Path,
	quest_build: &Path,
) -> Result<(), DynError> {
	let build_dependency = consumer_dependency(quest_build, None)?;
	let build_script =
		"fn main() -> quest_build::Result<()> { quest_build::emit_native_capabilities() }\n";
	let quest_dependency = consumer_dependency(quest, Some("quest-rs"))?;
	let quest_sys_dependency = consumer_dependency(quest_sys, None)?;

	write_package(
		work,
		"direct",
		&[("quest-sys", quest_sys_dependency)],
		Some(&build_dependency),
		Some(build_script),
	)?;
	write_package(
		work,
		"facade",
		&[("quest", quest_dependency.clone())],
		Some(&build_dependency),
		Some(build_script),
	)?;
	write_package(
		work,
		"wrapper",
		&[("quest", quest_dependency.clone())],
		None,
		None,
	)?;
	// Cargo relays metadata only to immediate dependents: the wrapped consumer
	// reads native capabilities through its own direct `quest` edge.
	write_package(
		work,
		"wrapped",
		&[
			(
				"quest-consumer-wrapper",
				consumer_dependency(Path::new("../wrapper"), None)?,
			),
			("quest", quest_dependency),
		],
		Some(&build_dependency),
		Some(build_script),
	)?;
	write_package(
		work,
		"renamed",
		&[("quantum", consumer_dependency(quest, Some("quest-rs"))?)],
		Some(&build_dependency),
		Some(build_script),
	)?;
	Ok(())
}

fn write_package(
	work: &Path,
	name: &str,
	dependencies: &[(&str, ConsumerDependency)],
	build_dependency: Option<&ConsumerDependency>,
	build_script: Option<&str>,
) -> Result<(), DynError> {
	let manifest = ConsumerManifest {
		lints: Some(ConsumerLints {
			rust: std::collections::BTreeMap::from([("unsafe_code", "forbid")]),
		}),
		workspace: None,
		package: Some(ConsumerPackage {
			name: format!("quest-consumer-{name}"),
			version: "0.0.0",
			edition: "2024",
			publish: false,
		}),
		dependencies: dependencies
			.iter()
			.map(|(name, dependency)| ((*name).to_owned(), dependency.clone()))
			.collect(),
		build_dependencies: build_dependency
			.map(|dependency| ("quest-build".to_owned(), dependency.clone()))
			.into_iter()
			.collect(),
	};
	write_toml(&work.join(name).join("Cargo.toml"), &manifest)?;
	if let Some(build_script) = build_script {
		write_file(&work.join(name).join("build.rs"), build_script)?;
	}
	Ok(())
}

/// Only quest-sys discovers: every other build script reads the capability
/// relay, so no other package's `OUT_DIR` may hold a `quest-native` tree.
fn check_only_quest_sys_discovers(target: &Path) -> Result<(), DynError> {
	let build = target.join("debug/build");
	let mut quest_sys = false;
	let mut others = Vec::new();
	for entry in fs::read_dir(&build).into_iter().flatten() {
		let directory = entry?.path();
		let name = directory
			.file_name()
			.and_then(OsStr::to_str)
			.unwrap_or_default()
			.to_owned();
		// Cargo names each build-script directory `<package>-<hash>`, or in its
		// newer layout nests `<hash>` directories under `<package>`.
		let (package, trees) = if directory.join("out").is_dir() {
			let package = name
				.rsplit_once('-')
				.filter(|(_, hash)| hash.chars().all(|digit| digit.is_ascii_hexdigit()))
				.map_or(name.as_str(), |(package, _)| package)
				.to_owned();
			(package, vec![directory.join("out/quest-native")])
		} else {
			let trees = fs::read_dir(&directory)?
				.map(|hash| hash.map(|hash| hash.path().join("out/quest-native")))
				.collect::<Result<Vec<_>, _>>()?;
			(name, trees)
		};
		for tree in trees.into_iter().filter(|tree| tree.is_dir()) {
			if package == "quest-sys" {
				quest_sys = true;
			} else {
				others.push(tree.display().to_string());
			}
		}
	}
	if !others.is_empty() {
		return Err(format!(
			"build scripts other than quest-sys ran CMake discovery: {}; inspect {}",
			others.join(", "),
			build.display()
		)
		.into());
	}
	if !quest_sys {
		return Err(format!(
			"quest-sys left no quest-native build tree in {}",
			build.display()
		)
		.into());
	}
	Ok(())
}

fn write_file(path: &Path, contents: &str) -> Result<(), DynError> {
	if let Some(parent) = path.parent() {
		fs::create_dir_all(parent)?;
	}
	fs::write(path, contents)?;
	Ok(())
}

fn facade_source(crate_name: &str) -> String {
	format!(
		"fn main() -> Result<(), Box<dyn std::error::Error>> {{\n    run()\n}}\n\n{}",
		facade_library_source(crate_name)
	)
}

fn facade_library_source(crate_name: &str) -> String {
	format!(
		r#"pub fn run() -> Result<(), Box<dyn std::error::Error>> {{
    let mode = std::env::args().nth(1).ok_or("supply cpu, omp or gpu")?;
    let (gpu, threads) = match mode.as_str() {{
        "cpu" => (false, false),
        "omp" => (false, true),
        "gpu" => (true, false),
        _ => return Err("supply cpu, omp or gpu".into()),
    }};
    let program = {crate_name}::circuit! {{
        qubit[2] q;
        h q[0];
        cx q[0], q[1];
        s q[1];
    }}?;
    let environment = {crate_name}::Environment::builder()
        .gpu(if gpu {{ {crate_name}::ExecutionMode::Enabled }} else {{ {crate_name}::ExecutionMode::Disabled }})
        .multithreading(if threads {{ {crate_name}::ExecutionMode::Enabled }} else {{ {crate_name}::ExecutionMode::Disabled }})
        .build()?;
    let capabilities = environment.capabilities();
    assert_eq!(capabilities.gpu, gpu);
    assert_eq!(capabilities.multithreaded, threads);
    println!("cuquantum={{}}", capabilities.cu_quantum);
    let mut prepared = environment.prepare(program.verify()?.lower()?.plan()?)?;
    let mut register = environment.state_vector({crate_name}::QubitCount::new(2)?)?;
    check_deployment(register.deployment(), false, gpu, threads);
    prepared.run(&mut register, &{crate_name}::RunInputs::default())?;
    let cloned = register.try_clone()?;
    check_deployment(cloned.deployment(), false, gpu, threads);
    let expected = [(std::f64::consts::FRAC_1_SQRT_2, 0.0), (0.0, 0.0), (0.0, 0.0), (0.0, std::f64::consts::FRAC_1_SQRT_2)];
    for state in [register.snapshot()?, cloned.snapshot()?] {{
        assert_eq!((state.nrows(), state.ncols()), (4, 1));
        for (row, (re, im)) in expected.into_iter().enumerate() {{
            assert!((state[(row, 0)].re - re).abs() < 1e-12);
            assert!((state[(row, 0)].im - im).abs() < 1e-12);
        }}
    }}
    assert!((register.total_probability()? - 1.0).abs() < 1e-12);
    assert!((cloned.total_probability()? - 1.0).abs() < 1e-12);
    let density = register.to_density()?;
    let density_clone = density.try_clone()?;
    for matrix in [density.snapshot()?, density_clone.snapshot()?] {{
        assert_eq!((matrix.nrows(), matrix.ncols()), (4, 4));
        for row in 0..4 {{
            for col in 0..4 {{
                let (ar, ai) = expected[row];
                let (br, bi) = expected[col];
                let re = ar * br + ai * bi;
                let im = ai * br - ar * bi;
                assert!((matrix[(row, col)].re - re).abs() < 1e-12);
                assert!((matrix[(row, col)].im - im).abs() < 1e-12);
            }}
        }}
    }}
    for item in [&density, &density_clone] {{
        check_deployment(item.deployment(), true, gpu, threads);
        assert!((item.total_probability()? - 1.0).abs() < 1e-12);
    }}
    println!("mode={{mode}}; statevector and density clones checked");
    Ok(())
}}

fn check_deployment(actual: {crate_name}::RegisterDeployment, density: bool, gpu: bool, threads: bool) {{
    assert_eq!(actual.is_density_matrix(), density);
    assert_eq!(actual.is_gpu_accelerated(), gpu);
    assert_eq!(actual.is_multithreaded(), threads);
    assert!(!actual.is_distributed());
    assert_eq!(actual.width(), 2);
    assert_eq!(actual.nodes(), 1);
    assert_eq!(actual.rank(), 0);
    assert_eq!(actual.local_amplitudes(), if density {{ 16 }} else {{ 4 }});
}}
"#
	)
}

const DIRECT_CLONE_CHECK: &str = r"    let clone = quest_sys::create_clone_qureg(&register)?;
    assert_eq!(quest_sys::get_qureg_deployment(&clone)?, deployment);
    for row in 0..16 {
        for col in 0..if density { 16 } else { 1 } {
            let original = if density {
                quest_sys::get_density_qureg_amp(&register, row, col)?
            } else {
                quest_sys::get_qureg_amp(&register, row)?
            };
            let copied = if density {
                quest_sys::get_density_qureg_amp(&clone, row, col)?
            } else {
                quest_sys::get_qureg_amp(&clone, row)?
            };
            assert!((copied.re - original.re).abs() < 1e-12);
            assert!((copied.im - original.im).abs() < 1e-12);
        }
    }
    assert!((quest_sys::calc_total_prob(&clone)? - 1.0).abs() < 1e-12);
    drop(clone);
";

#[cfg(target_os = "linux")]
fn inspect_elf(work: &Path, fixture: &str, executable: &Path) -> Result<(), DynError> {
	let mut readelf = Command::new("readelf");
	readelf.args([OsStr::new("-d"), executable.as_os_str()]);
	readelf.current_dir(work);
	clean_loader_environment(&mut readelf);
	let dynamic = run_captured(
		&mut readelf,
		&work.join(format!("{fixture}-readelf.log")),
		&format!("{fixture} ELF inspection"),
	)?;
	let dynamic = String::from_utf8_lossy(&dynamic.stdout);
	if !dynamic.contains("(RUNPATH)") || dynamic.contains("(RPATH)") {
		return Err(format!(
			"{fixture} does not use the required DT_RUNPATH loader policy; inspect {}",
			work.join(format!("{fixture}-readelf.log")).display()
		)
		.into());
	}

	let mut ldd = Command::new("ldd");
	ldd.arg(executable).current_dir(work);
	clean_loader_environment(&mut ldd);
	let closure = run_captured(
		&mut ldd,
		&work.join(format!("{fixture}-ldd.log")),
		&format!("{fixture} native closure inspection"),
	)?;
	let closure = String::from_utf8_lossy(&closure.stdout);
	if closure.contains("not found") || !closure.contains("libQuEST") {
		return Err(format!(
			"{fixture} has an incomplete native closure; inspect {}",
			work.join(format!("{fixture}-ldd.log")).display()
		)
		.into());
	}
	Ok(())
}

#[cfg(any(target_os = "macos", test))]
#[derive(Clone, Debug)]
struct MachoEvidence {
	executable: PathBuf,
	rpaths: Vec<PathBuf>,
	quest_rpaths: Vec<PathBuf>,
	binary_dependencies: Vec<String>,
	quest_id: String,
	quest_dependencies: Vec<String>,
	loaded_paths: Vec<PathBuf>,
}

#[cfg(target_os = "macos")]
fn inspect_macho(
	work: &Path,
	fixture: &str,
	executable: &Path,
	package: &quest_build::NativePackage,
	backend: Backend,
) -> Result<(), DynError> {
	let mut load_commands = Command::new("otool");
	load_commands.arg("-l").arg(executable).current_dir(work);
	clean_loader_environment(&mut load_commands);
	let load_commands = run_captured(
		&mut load_commands,
		&work.join(format!("{fixture}-otool-load-commands.log")),
		&format!("{fixture} Mach-O load command inspection"),
	)?;

	let mut binary_libraries = Command::new("otool");
	binary_libraries.arg("-L").arg(executable).current_dir(work);
	clean_loader_environment(&mut binary_libraries);
	let binary_libraries = run_captured(
		&mut binary_libraries,
		&work.join(format!("{fixture}-otool-libraries.log")),
		&format!("{fixture} Mach-O dependency inspection"),
	)?;

	let mut quest_id = Command::new("otool");
	quest_id.arg("-D").arg(package.library()).current_dir(work);
	clean_loader_environment(&mut quest_id);
	let quest_id = run_captured(
		&mut quest_id,
		&work.join(format!("{fixture}-quest-install-name.log")),
		&format!("{fixture} QuEST install name inspection"),
	)?;

	let mut quest_libraries = Command::new("otool");
	quest_libraries
		.arg("-L")
		.arg(package.library())
		.current_dir(work);
	clean_loader_environment(&mut quest_libraries);
	let quest_libraries = run_captured(
		&mut quest_libraries,
		&work.join(format!("{fixture}-quest-libraries.log")),
		&format!("{fixture} QuEST dependency inspection"),
	)?;

	let mut quest_load_commands = Command::new("otool");
	quest_load_commands
		.arg("-l")
		.arg(package.library())
		.current_dir(work);
	clean_loader_environment(&mut quest_load_commands);
	let quest_load_commands = run_captured(
		&mut quest_load_commands,
		&work.join(format!("{fixture}-quest-load-commands.log")),
		&format!("{fixture} QuEST Mach-O load command inspection"),
	)?;

	let mut diagnostic = Command::new(executable);
	diagnostic.current_dir(work).arg(backend.as_str());
	if fixture == "direct" {
		diagnostic.arg("sv");
	}
	clean_loader_environment(&mut diagnostic);
	diagnostic.env("DYLD_PRINT_LIBRARIES", "1");
	let loaded = run_captured(
		&mut diagnostic,
		&work.join(format!("{fixture}-dyld-loaded.log")),
		&format!("{fixture} dyld native closure diagnostic"),
	)?;
	let loaded_text = format!(
		"{}\n{}",
		String::from_utf8_lossy(&loaded.stdout),
		String::from_utf8_lossy(&loaded.stderr)
	);
	let evidence = MachoEvidence {
		executable: executable.to_owned(),
		rpaths: parse_otool_rpaths(&String::from_utf8_lossy(&load_commands.stdout)),
		quest_rpaths: parse_otool_rpaths(&String::from_utf8_lossy(&quest_load_commands.stdout)),
		binary_dependencies: parse_otool_install_names(&String::from_utf8_lossy(
			&binary_libraries.stdout,
		)),
		quest_id: parse_otool_id(&String::from_utf8_lossy(&quest_id.stdout))
			.ok_or_else(|| format!("{fixture} QuEST dylib has no install name"))?,
		quest_dependencies: parse_otool_install_names(&String::from_utf8_lossy(
			&quest_libraries.stdout,
		)),
		loaded_paths: parse_dyld_loaded_paths(&loaded_text),
	};
	validate_macho_evidence(&evidence, package.library(), package.runtime_library_dirs()).map_err(
		|error| {
			format!(
				"{fixture}: {error}; inspect {}/{}-*.log",
				work.display(),
				fixture
			)
			.into()
		},
	)
}

#[cfg(any(target_os = "macos", test))]
fn parse_otool_rpaths(output: &str) -> Vec<PathBuf> {
	let mut in_rpath = false;
	let mut rpaths = Vec::new();
	for line in output.lines().map(str::trim) {
		if line.starts_with("Load command ") {
			in_rpath = false;
		} else if line == "cmd LC_RPATH" {
			in_rpath = true;
		} else if in_rpath
			&& let Some(path) = line
				.strip_prefix("path ")
				.and_then(|path| path.split_once(" (offset ").map(|(path, _)| path))
		{
			rpaths.push(PathBuf::from(path));
			in_rpath = false;
		}
	}
	rpaths
}

#[cfg(any(target_os = "macos", test))]
fn parse_otool_install_names(output: &str) -> Vec<String> {
	output
		.lines()
		.skip(1)
		.filter_map(|line| line.trim().split_once(" (compatibility version "))
		.map(|(name, _)| name.to_owned())
		.collect()
}

#[cfg(any(target_os = "macos", test))]
fn parse_otool_id(output: &str) -> Option<String> {
	output
		.lines()
		.nth(1)
		.map(str::trim)
		.filter(|name| !name.is_empty())
		.map(str::to_owned)
}

#[cfg(any(target_os = "macos", test))]
fn parse_dyld_loaded_paths(output: &str) -> Vec<PathBuf> {
	output
		.lines()
		.filter_map(|line| {
			line.strip_prefix("dyld[")?
				.split_once(": ")
				.map(|(_, value)| value)
		})
		.filter_map(|value| {
			let value = value.trim_start();
			let value = if value.starts_with('<') {
				value.split_once("> ")?.1
			} else {
				value.strip_prefix("loaded: ").unwrap_or(value)
			};
			let path = PathBuf::from(value);
			path.is_absolute().then_some(path)
		})
		.collect()
}

#[cfg(any(target_os = "macos", test))]
fn validate_macho_evidence(
	evidence: &MachoEvidence,
	quest_library: &Path,
	runtime_dirs: &[PathBuf],
) -> Result<(), DynError> {
	let executable_rpaths =
		expand_rpaths(&evidence.rpaths, &evidence.executable, &evidence.executable)?;
	let quest_rpaths = expand_rpaths(&evidence.quest_rpaths, quest_library, &evidence.executable)?;
	for directory in runtime_dirs {
		let expected = directory.canonicalize()?;
		if !executable_rpaths
			.iter()
			.any(|path| path.canonicalize().is_ok_and(|path| path == expected))
		{
			return Err(format!("LC_RPATH is missing {}", directory.display()).into());
		}
	}
	if !evidence.binary_dependencies.contains(&evidence.quest_id) {
		return Err(format!(
			"executable does not reference QuEST install name {}",
			evidence.quest_id
		)
		.into());
	}
	let selected = quest_library.canonicalize()?;
	let binary_quest = resolve_install_name(
		&evidence.quest_id,
		&evidence.executable,
		&evidence.executable,
		&executable_rpaths,
	)?;
	if binary_quest != selected || !loaded_exactly(&evidence.loaded_paths, &selected) {
		return Err(format!(
			"dyld did not resolve and load selected QuEST library {}",
			quest_library.display()
		)
		.into());
	}
	if !evidence.quest_dependencies.iter().any(|name| {
		let file = Path::new(name)
			.file_name()
			.and_then(OsStr::to_str)
			.unwrap_or_default();
		file.starts_with("libomp") || file.starts_with("libgomp") || file.starts_with("libiomp")
	}) {
		return Err("installed QuEST does not declare an indirect OpenMP dependency".into());
	}
	for dependency in &evidence.binary_dependencies {
		if is_system_install_name(dependency) {
			continue;
		}
		let expected = resolve_install_name(
			dependency,
			&evidence.executable,
			&evidence.executable,
			&executable_rpaths,
		)?;
		if !loaded_exactly(&evidence.loaded_paths, &expected) {
			return Err(format!("dyld did not load executable dependency {dependency}").into());
		}
	}
	let inherited_rpaths = executable_rpaths
		.iter()
		.chain(quest_rpaths.iter())
		.cloned()
		.collect::<Vec<_>>();
	for dependency in &evidence.quest_dependencies {
		if dependency == &evidence.quest_id || is_system_install_name(dependency) {
			continue;
		}
		let expected = resolve_install_name(
			dependency,
			quest_library,
			&evidence.executable,
			&inherited_rpaths,
		)?;
		if !loaded_exactly(&evidence.loaded_paths, &expected) {
			return Err(
				format!("dyld did not load installed QuEST dependency {dependency}").into(),
			);
		}
	}
	Ok(())
}

#[cfg(any(target_os = "macos", test))]
fn expand_rpaths(
	paths: &[PathBuf],
	image: &Path,
	executable: &Path,
) -> Result<Vec<PathBuf>, DynError> {
	paths
		.iter()
		.map(|path| {
			let text = path
				.to_str()
				.ok_or_else(|| format!("non-UTF-8 Mach-O LC_RPATH: {}", path.display()))?;
			expand_load_path(text, image, executable)
		})
		.collect()
}

#[cfg(any(target_os = "macos", test))]
fn expand_load_path(reference: &str, image: &Path, executable: &Path) -> Result<PathBuf, DynError> {
	let path = if reference == "@loader_path" {
		image
			.parent()
			.ok_or_else(|| format!("Mach-O image has no parent: {}", image.display()))?
			.to_owned()
	} else if reference == "@executable_path" {
		executable
			.parent()
			.ok_or_else(|| format!("Mach-O executable has no parent: {}", executable.display()))?
			.to_owned()
	} else if let Some(relative) = reference.strip_prefix("@loader_path/") {
		image
			.parent()
			.ok_or_else(|| format!("Mach-O image has no parent: {}", image.display()))?
			.join(relative)
	} else if let Some(relative) = reference.strip_prefix("@executable_path/") {
		executable
			.parent()
			.ok_or_else(|| format!("Mach-O executable has no parent: {}", executable.display()))?
			.join(relative)
	} else if Path::new(reference).is_absolute() {
		PathBuf::from(reference)
	} else {
		return Err(format!("unsupported Mach-O load path {reference}").into());
	};
	Ok(path)
}

#[cfg(any(target_os = "macos", test))]
fn resolve_install_name(
	reference: &str,
	image: &Path,
	executable: &Path,
	rpaths: &[PathBuf],
) -> Result<PathBuf, DynError> {
	if let Some(relative) = reference.strip_prefix("@rpath/") {
		let candidates = rpaths
			.iter()
			.filter_map(|directory| directory.join(relative).canonicalize().ok())
			.collect::<BTreeSet<_>>();
		if candidates.len() > 1 {
			return Err(format!("ambiguous Mach-O install name {reference}").into());
		}
		return candidates
			.into_iter()
			.next()
			.ok_or_else(|| format!("unresolved Mach-O install name {reference}").into());
	}
	Ok(expand_load_path(reference, image, executable)?.canonicalize()?)
}

#[cfg(any(target_os = "macos", test))]
fn loaded_exactly(loaded: &[PathBuf], expected: &Path) -> bool {
	loaded
		.iter()
		.any(|path| path.canonicalize().is_ok_and(|path| path == expected))
}

#[cfg(any(target_os = "macos", test))]
fn is_system_install_name(name: &str) -> bool {
	name.starts_with("/usr/lib/") || name.starts_with("/System/Library/")
}

fn run_logged(command: &mut Command, log_path: &Path, action: &str) -> Result<(), DynError> {
	let log = File::create(log_path)?;
	let error_log = log.try_clone()?;
	let status = command
		.stdout(Stdio::from(log))
		.stderr(Stdio::from(error_log))
		.status()?;
	if !status.success() {
		return Err(format!("{action} failed ({status}); inspect {}", log_path.display()).into());
	}
	Ok(())
}

fn run_captured(command: &mut Command, log_path: &Path, action: &str) -> Result<Output, DynError> {
	let output = command.output()?;
	let mut evidence = output.stdout.clone();
	evidence.extend_from_slice(&output.stderr);
	fs::write(log_path, evidence)?;
	if !output.status.success() {
		return Err(format!(
			"{action} failed ({}); inspect {}",
			output.status,
			log_path.display()
		)
		.into());
	}
	Ok(output)
}

fn clean_loader_environment(command: &mut Command) -> &mut Command {
	let explicit = command
		.get_envs()
		.map(|(name, _)| name.to_os_string())
		.collect::<Vec<_>>();
	for name in env::vars_os().map(|(name, _)| name).chain(explicit) {
		let text = name.to_string_lossy();
		if text.starts_with("LD_") || text.starts_with("DYLD_") {
			command.env_remove(name);
		}
	}
	command
}

#[cfg(test)]
mod tests {
	use super::*;
	use googletest::prelude::*;
	use std::ffi::OsStr;
	use std::fs;
	use std::process::Command;

	#[cfg(unix)]
	#[gtest]
	fn consumer_build_executes_the_selected_cargo_path_with_spaces() -> googletest::Result<()> {
		use std::os::unix::fs::PermissionsExt as _;
		const CHILD: &str = "QUEST_SELECTED_CARGO_CHILD";
		if let Some(work) = env::var_os(CHILD) {
			let context = quest_build::NativeBuildContext::for_tooling(Path::new(&work), None)?;
			let output = cargo_command(&context, |cargo| context.command(cargo), Path::new(&work))
				.arg("--version")
				.output()?;
			expect_eq!(output.status.code(), Some(42));
			expect_eq!(output.stdout, b"selected cargo fixture\n");
			return Ok(());
		}
		let fixture = tempfile::tempdir()?;
		let selected = fixture.path().join("selected cargo");
		fs::write(
			&selected,
			"#!/bin/sh\nprintf 'selected cargo fixture\\n'\nexit 42\n",
		)?;
		fs::set_permissions(&selected, fs::Permissions::from_mode(0o755))?;
		let output = Command::new(env::current_exe()?)
			.args([
				"--exact",
				"native_consumers::tests::consumer_build_executes_the_selected_cargo_path_with_spaces",
				"--nocapture",
			])
			.env(CHILD, fixture.path())
			.env("CARGO", &selected)
			.output()?;
		expect_true!(
			output.status.success(),
			"{} {}",
			String::from_utf8_lossy(&output.stdout),
			String::from_utf8_lossy(&output.stderr)
		);
		Ok(())
	}

	/// A registry whose only `leaf` release is yanked after the repository
	/// locked it, as crates.io did to `private-gemm-x86` 0.1.20.
	#[gtest]
	fn consumer_locking_keeps_a_repository_pin_yanked_upstream() -> googletest::Result<()> {
		const CHECKSUM: &str = "0000000000000000000000000000000000000000000000000000000000000000";
		let fixture = tempfile::tempdir()?;
		let root = fixture.path();
		let registry = root.join("registry");
		write_file(
			&registry.join("index/le/af/leaf"),
			&format!(
				"{{\"name\":\"leaf\",\"vers\":\"0.1.0\",\"deps\":[],\"cksum\":\"{CHECKSUM}\",\"features\":{{}},\"yanked\":true}}\n"
			),
		)
		.or_fail()?;
		write_file(&registry.join("leaf-0.1.0.crate"), "").or_fail()?;
		write_file(
			&root.join("cargo-home/config.toml"),
			&format!(
				"[source.crates-io]\nreplace-with = 'fixture'\n[source.fixture]\nlocal-registry = '{}'\n",
				registry.display()
			),
		)
		.or_fail()?;
		let repository = root.join("repository");
		write_file(
			&repository.join("Cargo.lock"),
			&format!(
				"version = 4\n\n[[package]]\nname = \"leaf\"\nversion = \"0.1.0\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\nchecksum = \"{CHECKSUM}\"\n"
			),
		)
		.or_fail()?;
		let work = root.join("work");
		write_file(
			&work.join("Cargo.toml"),
			"[package]\nname = 'consumer'\nversion = '0.0.0'\nedition = '2024'\n[dependencies]\nleaf = '0.1'\n",
		)
		.or_fail()?;
		write_file(&work.join("src/lib.rs"), "").or_fail()?;
		let cargo = || {
			let mut command = Command::new(env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
			command
				.current_dir(&work)
				.env("CARGO_HOME", root.join("cargo-home"));
			command
		};

		// The premise: resolving afresh cannot select the yanked release.
		let fresh = cargo().args(["generate-lockfile", "--offline"]).output()?;
		expect_false!(fresh.status.success());
		expect_that!(
			String::from_utf8_lossy(&fresh.stderr),
			contains_substring("yanked")
		);

		lock_consumer_dependencies(cargo(), &repository, &work).or_fail()?;
		let locked = cargo()
			.args(["metadata", "--locked", "--offline", "--format-version", "1"])
			.output()?;
		let lock = fs::read_to_string(work.join("Cargo.lock"))?;
		expect_that!(lock, contains_substring("name = \"consumer\""));
		expect_that!(
			lock,
			contains_substring("name = \"leaf\"\nversion = \"0.1.0\"")
		);
		expect_that!(
			String::from_utf8_lossy(&locked.stderr),
			not(contains_substring("needs to be updated"))
		);
		Ok(())
	}

	#[gtest]
	fn toolchain_channel_uses_toml_syntax_and_section() -> googletest::Result<()> {
		let temporary = tempfile::tempdir().or_fail()?;
		let path = temporary.path().join("rust-toolchain.toml");
		for contents in [
			"[unrelated]\nchannel = 'wrong'\n[toolchain]\nchannel = 'nightly' # valid comment\n",
			"[toolchain]\nchannel = \"nightl\\u0079\"\ncomponents = ['rustfmt']\n",
		] {
			fs::write(&path, contents).or_fail()?;
			expect_that!(read_toolchain(&path).or_fail()?, eq("nightly"));
		}
		for contents in [
			"[unrelated]\nchannel = \"nightly\"\n",
			"[toolchain]\nchannel = \"nightly\"\nchannel = \"stable\"\n",
		] {
			fs::write(&path, contents).or_fail()?;
			expect_that!(read_toolchain(&path).is_err(), eq(true));
		}
		Ok(())
	}

	#[gtest]
	fn consumer_manifest_preserves_dependency_names_and_paths() -> googletest::Result<()> {
		let temporary = tempfile::tempdir().or_fail()?;
		let dependency = Path::new("/tmp/dependency 😀 with \"quotes\" and \\backslash");
		write_package(
			temporary.path(),
			"renamed",
			&[(
				"quantum",
				consumer_dependency(dependency, Some("quest-rs")).or_fail()?,
			)],
			None,
			None,
		)
		.or_fail()?;
		let contents = fs::read_to_string(temporary.path().join("renamed/Cargo.toml")).or_fail()?;
		let manifest: toml::Value = toml::from_str(&contents).or_fail()?;
		let quantum = manifest
			.get("dependencies")
			.and_then(|value| value.get("quantum"))
			.or_fail()?;
		expect_that!(
			quantum.get("path").and_then(toml::Value::as_str),
			some(eq(dependency.to_str().or_fail()?))
		);
		verify_that!(
			quantum.get("package").and_then(toml::Value::as_str),
			some(eq("quest-rs"))
		)
	}

	#[gtest]
	fn fixture_is_a_separate_workspace_with_all_consumer_shapes() -> googletest::Result<()> {
		let temporary = tempfile::tempdir().or_fail()?;
		let fixture = temporary.path().join("consumer fixture with spaces");
		let repository = Path::new(env!("CARGO_MANIFEST_DIR"))
			.parent()
			.and_then(Path::parent)
			.and_then(Path::parent)
			.or_fail()?;

		write_consumer_workspace(repository, &fixture, "nightly-2026-09-06").or_fail()?;

		let metadata = Command::new("cargo")
			.args([
				OsStr::new("metadata"),
				OsStr::new("--offline"),
				OsStr::new("--no-deps"),
				OsStr::new("--format-version=1"),
				OsStr::new("--manifest-path"),
			])
			.arg(fixture.join("Cargo.toml"))
			.output()
			.or_fail()?;
		expect_that!(metadata.status.success(), eq(true));

		let metadata: serde_json::Value = serde_json::from_slice(&metadata.stdout).or_fail()?;
		let packages = metadata["packages"].as_array().or_fail()?;
		let names = packages
			.iter()
			.filter_map(|package| package["name"].as_str())
			.collect::<Vec<_>>();
		expect_that!(
			names.iter().all(|name| name.starts_with("quest-consumer-")),
			eq(true)
		);
		expect_that!(names, len(eq(5)));

		let direct = fs::read_to_string(fixture.join("direct/src/main.rs")).or_fail()?;
		let modes = fs::read_to_string(fixture.join("direct/src/bin/native-modes.rs")).or_fail()?;
		let facade = fs::read_to_string(fixture.join("facade/src/main.rs")).or_fail()?;
		let wrapped = fs::read_to_string(fixture.join("wrapped/Cargo.toml")).or_fail()?;
		let renamed = fs::read_to_string(fixture.join("renamed/Cargo.toml")).or_fail()?;
		expect_that!(
			direct,
			contains_substring("quest_sys::create_custom_qureg(")
		);
		expect_that!(direct, contains_substring("create_clone_qureg"));
		expect_that!(modes, contains_substring("is_multithreaded"));
		expect_that!(
			facade,
			contains_substring("environment.prepare(program.verify()?.lower()?.plan()?)")
		);
		expect_that!(wrapped, contains_substring("quest-consumer-wrapper"));
		// Cargo relays metadata only to immediate dependents, so the wrapped
		// consumer reads native capabilities through its own `quest` edge.
		let wrapped: toml::Value = toml::from_str(&wrapped).or_fail()?;
		expect_that!(
			wrapped["dependencies"]["quest"]["package"].as_str(),
			some(eq("quest-rs"))
		);
		for fixture_name in ["direct", "facade", "wrapped", "renamed"] {
			let build =
				fs::read_to_string(fixture.join(fixture_name).join("build.rs")).or_fail()?;
			expect_that!(
				build,
				contains_substring("quest_build::emit_native_capabilities()")
			);
		}
		verify_that!(renamed, contains_substring("package = \"quest-rs\""))
	}

	#[gtest]
	fn only_quest_sys_build_scripts_hold_a_native_cmake_tree() -> googletest::Result<()> {
		let temporary = tempfile::tempdir().or_fail()?;
		let target = temporary.path();
		let tree = |package: &str| {
			target
				.join("debug/build")
				.join(package)
				.join("out/quest-native")
		};
		expect_true!(check_only_quest_sys_discovers(target).is_err());
		fs::create_dir_all(tree("quest-sys-0123456789abcdef")).or_fail()?;
		fs::create_dir_all(target.join("debug/build/quest-rs-fedcba9876543210/out")).or_fail()?;
		check_only_quest_sys_discovers(target).or_fail()?;
		fs::create_dir_all(tree("quest-consumer-facade-0011223344556677")).or_fail()?;
		let error = check_only_quest_sys_discovers(target).err().or_fail()?;
		expect_that!(
			error.to_string(),
			contains_substring("quest-consumer-facade")
		);

		// Cargo's newer build-directory layout: build/<package>/<hash>/out.
		let temporary = tempfile::tempdir().or_fail()?;
		let target = temporary.path();
		let tree = |package: &str| {
			target
				.join("debug/build")
				.join(package)
				.join("a07cf480b6da7d07/out/quest-native")
		};
		expect_true!(check_only_quest_sys_discovers(target).is_err());
		fs::create_dir_all(tree("quest-sys")).or_fail()?;
		check_only_quest_sys_discovers(target).or_fail()?;
		fs::create_dir_all(tree("quest-rs")).or_fail()?;
		let error = check_only_quest_sys_discovers(target).err().or_fail()?;
		verify_that!(error.to_string(), contains_substring("quest-rs"))
	}

	#[gtest]
	fn child_process_loader_overrides_are_removed() {
		let mut command = Command::new("true");
		command
			.env("LD_LIBRARY_PATH", "/wrong")
			.env("LD_PRELOAD", "/wrong.so")
			.env("LD_AUDIT", "/wrong-audit.so")
			.env("LD_DEBUG", "libs")
			.env("DYLD_LIBRARY_PATH", "/wrong")
			.env("DYLD_FALLBACK_LIBRARY_PATH", "/wrong")
			.env("DYLD_FRAMEWORK_PATH", "/wrong")
			.env("DYLD_INSERT_LIBRARIES", "/wrong.dylib")
			.env("DYLD_PRINT_LIBRARIES", "1");

		clean_loader_environment(&mut command);

		let entries = command.get_envs().collect::<Vec<_>>();
		for variable in [
			"LD_LIBRARY_PATH",
			"LD_PRELOAD",
			"LD_AUDIT",
			"LD_DEBUG",
			"DYLD_LIBRARY_PATH",
			"DYLD_FALLBACK_LIBRARY_PATH",
			"DYLD_FRAMEWORK_PATH",
			"DYLD_INSERT_LIBRARIES",
			"DYLD_PRINT_LIBRARIES",
		] {
			expect_that!(
				entries
					.iter()
					.any(|(name, value)| { *name == OsStr::new(variable) && value.is_none() }),
				eq(true)
			);
		}
	}

	#[gtest]
	fn macho_parsers_extract_rpaths_install_names_and_loaded_libraries() -> googletest::Result<()> {
		let commands = "Load command 1\n          cmd LC_RPATH\n      cmdsize 56\n         path /opt/QuEST lib (offset 12)\nLoad command 2\n          cmd LC_LOAD_DYLIB\n";
		let dependencies = "/tmp/consumer:\n\t@rpath/libQuEST.dylib (compatibility version 4.3.0, current version 4.3.0)\n\t/usr/lib/libc++.1.dylib (compatibility version 1.0.0, current version 1.0.0)\n";
		let id = "/opt/QuEST/lib/libQuEST.dylib:\n@rpath/libQuEST.dylib\n";
		let loaded = "dyld[2718]: <A1B2> /opt/QuEST lib/libQuEST.dylib\ndyld[2718]: <C3D4> /opt/OpenMP/lib/libomp.dylib\n";

		expect_that!(
			parse_otool_rpaths(commands),
			elements_are![eq(&PathBuf::from("/opt/QuEST lib"))]
		);
		expect_that!(
			parse_otool_install_names(dependencies),
			elements_are![eq("@rpath/libQuEST.dylib"), eq("/usr/lib/libc++.1.dylib")]
		);
		expect_that!(parse_otool_id(id), some(eq("@rpath/libQuEST.dylib")));
		verify_that!(
			parse_dyld_loaded_paths(loaded),
			elements_are![
				eq(&PathBuf::from("/opt/QuEST lib/libQuEST.dylib")),
				eq(&PathBuf::from("/opt/OpenMP/lib/libomp.dylib"))
			]
		)
	}

	#[gtest]
	fn bare_macho_path_anchors_resolve_to_image_directories() -> googletest::Result<()> {
		let image = Path::new("/opt/quest/lib/libQuEST.dylib");
		let executable = Path::new("/opt/consumer/bin/consumer");
		verify_that!(
			expand_rpaths(
				&[
					PathBuf::from("@loader_path"),
					PathBuf::from("@executable_path")
				],
				image,
				executable,
			)
			.or_fail()?,
			elements_are![
				eq(&PathBuf::from("/opt/quest/lib")),
				eq(&PathBuf::from("/opt/consumer/bin"))
			]
		)
	}

	#[gtest]
	fn macho_evidence_requires_selected_quest_and_indirect_openmp() -> googletest::Result<()> {
		let temporary = tempfile::tempdir().or_fail()?;
		let quest_dir = temporary.path().join("quest/lib");
		let omp_dir = temporary.path().join("omp/lib");
		fs::create_dir_all(&quest_dir).or_fail()?;
		fs::create_dir_all(&omp_dir).or_fail()?;
		let quest = quest_dir.join("libQuEST.dylib");
		let omp = omp_dir.join("libomp.dylib");
		fs::write(&quest, "quest").or_fail()?;
		fs::write(&omp, "omp").or_fail()?;
		let evidence = MachoEvidence {
			executable: temporary.path().join("consumer"),
			rpaths: vec![quest_dir.clone(), omp_dir.clone()],
			quest_rpaths: Vec::new(),
			binary_dependencies: vec!["@rpath/libQuEST.dylib".into()],
			quest_id: "@rpath/libQuEST.dylib".into(),
			quest_dependencies: vec!["@rpath/libQuEST.dylib".into(), "@rpath/libomp.dylib".into()],
			loaded_paths: vec![quest.clone(), omp.clone()],
		};
		validate_macho_evidence(&evidence, &quest, &[quest_dir.clone(), omp_dir]).or_fail()?;

		let wrong_quest = MachoEvidence {
			loaded_paths: vec![temporary.path().join("other/libQuEST.dylib"), omp],
			..evidence.clone()
		};
		expect_that!(
			validate_macho_evidence(&wrong_quest, &quest, std::slice::from_ref(&quest_dir))
				.is_err(),
			eq(true)
		);
		let missing_omp = MachoEvidence {
			loaded_paths: vec![quest.clone()],
			..evidence
		};
		verify_that!(
			validate_macho_evidence(&missing_omp, &quest, &[quest_dir]).is_err(),
			eq(true)
		)
	}

	#[gtest]
	fn macho_evidence_rejects_a_shadowed_absolute_openmp_install_name() -> googletest::Result<()> {
		let temporary = tempfile::tempdir().or_fail()?;
		let quest_dir = temporary.path().join("quest/lib");
		let omp_dir = temporary.path().join("omp/lib");
		let shadow_dir = temporary.path().join("shadow/lib");
		for directory in [&quest_dir, &omp_dir, &shadow_dir] {
			fs::create_dir_all(directory).or_fail()?;
		}
		let quest = quest_dir.join("libQuEST.dylib");
		let omp = omp_dir.join("libomp.dylib");
		let shadow = shadow_dir.join("libomp.dylib");
		for file in [&quest, &omp, &shadow] {
			fs::write(file, "fixture").or_fail()?;
		}
		let evidence = MachoEvidence {
			executable: temporary.path().join("consumer"),
			rpaths: vec![quest_dir.clone(), omp_dir.clone()],
			quest_rpaths: Vec::new(),
			binary_dependencies: vec!["@rpath/libQuEST.dylib".into()],
			quest_id: "@rpath/libQuEST.dylib".into(),
			quest_dependencies: vec!["@rpath/libQuEST.dylib".into(), omp.display().to_string()],
			loaded_paths: vec![quest.clone(), shadow],
		};

		verify_that!(
			validate_macho_evidence(&evidence, &quest, &[quest_dir, omp_dir]).is_err(),
			eq(true)
		)
	}

	#[gtest]
	fn macho_evidence_rejects_shadowed_rpath_and_loader_path_dependencies() -> googletest::Result<()>
	{
		let temporary = tempfile::tempdir().or_fail()?;
		let quest_dir = temporary.path().join("quest/lib");
		let omp_dir = temporary.path().join("omp/lib");
		let shadow_dir = temporary.path().join("shadow/lib");
		for directory in [&quest_dir, &omp_dir, &shadow_dir] {
			fs::create_dir_all(directory).or_fail()?;
		}
		let quest = quest_dir.join("libQuEST.dylib");
		let omp = omp_dir.join("libomp.dylib");
		let loader_omp = quest_dir.join("libomp.dylib");
		let shadow = shadow_dir.join("libomp.dylib");
		for file in [&quest, &omp, &loader_omp, &shadow] {
			fs::write(file, "fixture").or_fail()?;
		}
		let mut evidence = MachoEvidence {
			executable: temporary.path().join("consumer"),
			rpaths: vec![quest_dir.clone(), omp_dir.clone()],
			quest_rpaths: Vec::new(),
			binary_dependencies: vec!["@rpath/libQuEST.dylib".into()],
			quest_id: "@rpath/libQuEST.dylib".into(),
			quest_dependencies: vec!["@rpath/libQuEST.dylib".into(), "@rpath/libomp.dylib".into()],
			loaded_paths: vec![quest.clone(), shadow],
		};
		expect_that!(
			validate_macho_evidence(&evidence, &quest, &[quest_dir.clone(), omp_dir.clone()])
				.is_err(),
			eq(true)
		);

		evidence.quest_dependencies[1] = "@loader_path/libomp.dylib".into();
		verify_that!(
			validate_macho_evidence(&evidence, &quest, &[quest_dir, omp_dir]).is_err(),
			eq(true)
		)
	}

	#[gtest]
	fn macho_evidence_rejects_ambiguous_rpath_resolution() -> googletest::Result<()> {
		let temporary = tempfile::tempdir().or_fail()?;
		let quest_dir = temporary.path().join("quest/lib");
		let omp_dir = temporary.path().join("omp/lib");
		let shadow_dir = temporary.path().join("shadow/lib");
		for directory in [&quest_dir, &omp_dir, &shadow_dir] {
			fs::create_dir_all(directory).or_fail()?;
		}
		let quest = quest_dir.join("libQuEST.dylib");
		let omp = omp_dir.join("libomp.dylib");
		let shadow = shadow_dir.join("libomp.dylib");
		for file in [&quest, &omp, &shadow] {
			fs::write(file, "fixture").or_fail()?;
		}
		let evidence = MachoEvidence {
			executable: temporary.path().join("consumer"),
			rpaths: vec![quest_dir.clone(), omp_dir.clone(), shadow_dir],
			quest_rpaths: Vec::new(),
			binary_dependencies: vec!["@rpath/libQuEST.dylib".into()],
			quest_id: "@rpath/libQuEST.dylib".into(),
			quest_dependencies: vec!["@rpath/libQuEST.dylib".into(), "@rpath/libomp.dylib".into()],
			loaded_paths: vec![quest.clone(), omp],
		};
		verify_that!(
			validate_macho_evidence(&evidence, &quest, &[quest_dir, omp_dir]).is_err(),
			eq(true)
		)
	}

	/// Regression for #3: the default survives because the command starts from
	/// the captured context, and a captured value wins over it.
	#[gtest]
	fn consumer_cargo_defaults_to_four_jobs_only_when_the_captured_context_lacks_them()
	-> googletest::Result<()> {
		let fixture = tempfile::tempdir().or_fail()?;
		let mut request =
			quest_build::NativeBuildContext::for_tooling(fixture.path(), None)?.request();
		request.environment.remove(OsStr::new("CARGO_BUILD_JOBS"));
		let without = request.clone().capture()?;
		request
			.environment
			.insert("CARGO_BUILD_JOBS".into(), "11".into());
		let with = request.capture()?;
		for (context, expected) in [(&without, "4"), (&with, "11")] {
			let command = cargo_command(context, |cargo| context.command(cargo), fixture.path());
			let jobs = command
				.get_envs()
				.find(|(name, _)| *name == OsStr::new("CARGO_BUILD_JOBS"))
				.and_then(|(_, value)| value);
			expect_that!(jobs, some(eq(OsStr::new(expected))));
		}
		Ok(())
	}

	#[gtest]
	fn consumer_build_uses_selected_cargo_without_a_rustup_toolchain_argument()
	-> googletest::Result<()> {
		let temporary = tempfile::tempdir().or_fail()?;
		let context = quest_build::NativeBuildContext::for_tooling(temporary.path(), None)?;
		let mut command = cargo_command(&context, |cargo| context.command(cargo), temporary.path());
		command.arg("build");
		let arguments = command
			.get_args()
			.map(|argument| argument.to_string_lossy().into_owned())
			.collect::<Vec<_>>();
		expect_that!(
			command.get_program(),
			eq(context
				.value("CARGO")
				.unwrap_or_else(|| OsStr::new("cargo")))
		);
		verify_that!(arguments, elements_are![eq("build")])
	}

	#[gtest]
	fn explicit_nonempty_work_directory_is_rejected_without_overwriting_it()
	-> googletest::Result<()> {
		let temporary = tempfile::tempdir().or_fail()?;
		let marker = temporary.path().join("keep.txt");
		fs::write(&marker, "owned by caller").or_fail()?;

		let result = prepare_work_directory(Some(temporary.path().to_owned()));

		expect_that!(result, err(anything()));
		verify_that!(fs::read_to_string(marker).or_fail()?, eq("owned by caller"))
	}
}
