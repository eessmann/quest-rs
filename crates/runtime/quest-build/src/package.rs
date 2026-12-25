use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;
use std::process::Command;

use crate::{Result, invalid, io, runtime_link_args};

/// Generated CXX translation units and local wrapper inputs, without compiling.
#[derive(Clone, Debug, Default)]
pub struct BridgeInputs {
	pub sources: Vec<PathBuf>,
	pub include_directories: Vec<PathBuf>,
}

/// An installed package and its evaluated consumer requirements.
///
/// Evaluated results cannot be edited into an unvalidated configuration.
/// ```compile_fail
/// fn alter(package: &mut quest_build::NativePackage) {
///     package.version = "4.3.99".into();
/// }
/// ```
#[derive(Clone, Debug)]
#[expect(
	clippy::struct_excessive_bools,
	reason = "Independent installed SDK capabilities, not a state machine"
)]
pub struct NativePackage {
	/// Validated native Cargo target triple.
	pub(crate) target: String,
	/// Evaluated `CMake` configuration used by the bridge and executable witnesses.
	pub(crate) profile: String,
	pub(crate) prefix: PathBuf,
	pub(crate) version: String,
	pub(crate) mpi_enabled: bool,
	pub(crate) subcommunicators_enabled: bool,
	/// Canonical compiler identity; never invoke a symlink target in place of its wrapper.
	pub(crate) compiler: PathBuf,
	/// The executable path selected by `CMake`, preserving wrapper invocation identity.
	pub(crate) compiler_invocation: PathBuf,
	pub(crate) compiler_arguments: Vec<String>,
	pub(crate) implicit_link_dirs: Vec<PathBuf>,
	pub(crate) cmake: PathBuf,
	pub(crate) dynamic_loader_libraries: Vec<String>,
	pub(crate) openmp_enabled: bool,
	pub(crate) gpu_enabled: bool,
	pub(crate) cuquantum_enabled: bool,
	pub(crate) compiler_id: String,
	pub(crate) compiler_version: String,
	pub(crate) headers: crate::parser::HeaderContext,
	pub(crate) library: PathBuf,
	pub(crate) link_search_dirs: Vec<PathBuf>,
	pub(crate) framework_search_dirs: Vec<PathBuf>,
	pub(crate) link_libraries: Vec<String>,
	pub(crate) link_options: Vec<String>,
	pub(crate) runtime_library_dirs: Vec<PathBuf>,
	pub(crate) context: crate::NativeBuildContext,
	pub(crate) watched_inputs: BTreeSet<PathBuf>,
	pub(crate) bridge_archive: Option<PathBuf>,
	pub(crate) build_directory: PathBuf,
	pub(crate) mpi_probe: PathBuf,
	pub(crate) exact_library_files: BTreeMap<String, PathBuf>,
}

impl NativePackage {
	/// Emit Cargo invalidation directives separately from discovery.
	/// # Errors
	/// Reports inaccessible output directories.
	pub fn emit_cargo_input_metadata(&self) -> Result<()> {
		self.context.emit_environment_watches();
		crate::probe::emit_input_watches_in(
			self.watched_inputs.clone(),
			self.context.value("OUT_DIR"),
		)
	}

	/// Read the evaluated `target`.
	#[must_use]
	pub fn target(&self) -> &str {
		&self.target
	}
	/// Read the evaluated `profile`.
	#[must_use]
	pub fn profile(&self) -> &str {
		&self.profile
	}
	/// Read the evaluated `prefix`.
	#[must_use]
	pub fn prefix(&self) -> &std::path::Path {
		&self.prefix
	}
	/// Read the evaluated `version`.
	#[must_use]
	pub fn version(&self) -> &str {
		&self.version
	}
	/// Read the evaluated `mpi_enabled`.
	#[must_use]
	pub const fn mpi_enabled(&self) -> bool {
		self.mpi_enabled
	}
	/// Read the evaluated `subcommunicators_enabled`.
	#[must_use]
	pub const fn subcommunicators_enabled(&self) -> bool {
		self.subcommunicators_enabled
	}
	/// Read the evaluated `compiler`.
	#[must_use]
	pub fn compiler(&self) -> &std::path::Path {
		&self.compiler
	}
	/// Read the evaluated `compiler_invocation`.
	#[must_use]
	pub fn compiler_invocation(&self) -> &std::path::Path {
		&self.compiler_invocation
	}
	/// Read the evaluated `compiler_arguments`.
	#[must_use]
	pub fn compiler_arguments(&self) -> &[String] {
		&self.compiler_arguments
	}
	/// Read the evaluated `implicit_link_dirs`.
	#[must_use]
	pub fn implicit_link_dirs(&self) -> &[PathBuf] {
		&self.implicit_link_dirs
	}
	/// Read the evaluated `cmake`.
	#[must_use]
	pub fn cmake(&self) -> &std::path::Path {
		&self.cmake
	}
	/// Read the evaluated `dynamic_loader_libraries`.
	#[must_use]
	pub fn dynamic_loader_libraries(&self) -> &[String] {
		&self.dynamic_loader_libraries
	}
	/// Read the evaluated `openmp_enabled`.
	#[must_use]
	pub const fn openmp_enabled(&self) -> bool {
		self.openmp_enabled
	}
	/// Read the evaluated `gpu_enabled`.
	#[must_use]
	pub const fn gpu_enabled(&self) -> bool {
		self.gpu_enabled
	}
	/// Read the evaluated `cuquantum_enabled`.
	#[must_use]
	pub const fn cuquantum_enabled(&self) -> bool {
		self.cuquantum_enabled
	}
	/// Read the evaluated `compiler_id`.
	#[must_use]
	pub fn compiler_id(&self) -> &str {
		&self.compiler_id
	}
	/// Read the evaluated `compiler_version`.
	#[must_use]
	pub fn compiler_version(&self) -> &str {
		&self.compiler_version
	}
	/// Start a rediscovery command: a child command from the captured native
	/// context that pins the selectors which chose this package, so that a
	/// discovery inside the child finds the same package.
	///
	/// `QUEST_ROOT` is pinned to the evaluated prefix, and `CXX` to the
	/// evaluated compiler invocation unless the captured context selected a
	/// compiler itself. Settings the caller adds afterwards survive.
	#[must_use]
	pub fn rediscovery_command(&self, program: impl AsRef<std::ffi::OsStr>) -> Command {
		let mut command = self.context.command(program);
		command.env("QUEST_ROOT", &self.prefix);
		// Preserve wrapper arguments and module dispatch the context selected.
		if self.context.value("CXX").is_none() {
			command.env("CXX", &self.compiler_invocation);
		}
		command
	}

	/// The finished, ordered argument list for a C/C++ frontend parsing the
	/// installed `QuEST` headers exactly as the native build compiled them.
	///
	/// In order: the `QuEST` include roots, the filtered compiler arguments,
	/// includes, system and implicit includes, definitions, the filtered
	/// frontend flags, `-target <triple>`, and the evaluated `-isysroot` with
	/// its SDK include and framework directories. The parser adds only its own
	/// language selection and resource directory.
	#[must_use]
	pub fn parser_arguments(&self) -> Vec<String> {
		self.headers.parser_arguments(&self.prefix, &self.target)
	}
	/// Read the evaluated `library`.
	#[must_use]
	pub fn library(&self) -> &std::path::Path {
		&self.library
	}
	/// Read the evaluated `link_search_dirs`.
	#[must_use]
	pub fn link_search_dirs(&self) -> &[PathBuf] {
		&self.link_search_dirs
	}
	/// Read the evaluated `framework_search_dirs`.
	#[must_use]
	pub fn framework_search_dirs(&self) -> &[PathBuf] {
		&self.framework_search_dirs
	}
	/// Read the evaluated `link_libraries`.
	#[must_use]
	pub fn link_libraries(&self) -> &[String] {
		&self.link_libraries
	}
	/// Read the evaluated `link_options`.
	#[must_use]
	pub fn link_options(&self) -> &[String] {
		&self.link_options
	}
	/// Read the evaluated `runtime_library_dirs`.
	#[must_use]
	pub fn runtime_library_dirs(&self) -> &[PathBuf] {
		&self.runtime_library_dirs
	}

	/// Whether the evaluated installed package supports the public MPI adapter.
	#[must_use]
	pub const fn supports_mpi_subcommunicators(&self) -> bool {
		self.mpi_enabled && self.subcommunicators_enabled
	}

	/// Publish this package's capabilities for `quest-sys`: the native
	/// capability cfg and runtime link arguments for its own targets, and the
	/// same facts as metadata under its `links` key, for `quest` to relay.
	///
	/// # Errors
	/// Returns an error when a runtime option cannot be safely represented.
	pub fn publish_native_capabilities(&self) -> Result<()> {
		for directive in self.capability_publication()? {
			println!("{directive}");
		}
		Ok(())
	}

	pub(crate) fn capability_publication(&self) -> Result<Vec<String>> {
		let capabilities = crate::relay::Capabilities {
			mpi_enabled: self.mpi_enabled,
			subcommunicators_enabled: self.subcommunicators_enabled,
			runtime_link_args: runtime_options(
				&self.target,
				&self.link_options,
				&self.runtime_library_dirs,
			)?,
		};
		let mut directives = capabilities.directives();
		directives.extend(capabilities.metadata()?);
		Ok(directives)
	}

	/// Emit the ``CMake`` bridge archive and ordered native library requirements.
	///
	/// # Errors
	/// Returns an error for paths or options that Cargo cannot represent.
	pub fn emit_cargo_link_metadata(&self) -> Result<()> {
		self.emit_cargo_input_metadata()?;
		self.validate_link_search()?;
		if let Some(archive) = &self.bridge_archive {
			let parent = archive
				.parent()
				.ok_or_else(|| invalid("bridge archive has no parent"))?;
			println!("cargo:rustc-link-search=native={}", parent.display());
			println!("cargo:rustc-link-lib=static=quest_bridge");
		}
		for directory in &self.link_search_dirs {
			println!("cargo:rustc-link-search=native={}", directory.display());
		}
		for directory in &self.framework_search_dirs {
			println!("cargo:rustc-link-search=framework={}", directory.display());
		}
		for library in &self.link_libraries {
			println!("cargo:rustc-link-lib={library}");
		}
		Ok(())
	}

	pub(crate) fn validate_link_search(&self) -> Result<()> {
		let directories = self
			.bridge_archive
			.as_ref()
			.and_then(|archive| archive.parent())
			.map(std::path::Path::to_owned)
			.into_iter()
			.chain(self.link_search_dirs.iter().cloned())
			.collect::<Vec<_>>();
		validate_library_resolution(&directories, &self.exact_library_files)
	}
}

fn runtime_options(
	target: &str,
	link_options: &[String],
	directories: &[PathBuf],
) -> Result<Vec<String>> {
	let target_os = if target.ends_with("-apple-darwin") {
		"macos"
	} else {
		"linux"
	};
	let mut options = link_options.to_vec();
	options.extend(runtime_link_args(target_os, directories)?);
	if target_os == "macos" {
		let mut seen_rpaths = BTreeSet::new();
		options.retain(|option| {
			!option.starts_with("-Wl,-rpath,") || seen_rpaths.insert(option.clone())
		});
	}
	Ok(options)
}

pub fn validate_library_resolution(
	directories: &[PathBuf],
	files: &BTreeMap<String, PathBuf>,
) -> Result<()> {
	for (name, expected) in files {
		let first = directories
			.iter()
			.flat_map(|directory| {
				// ld64 prefers a text stub to the dylib in the same directory.
				// A matching earlier archive also shadows a later dylib.
				name.strip_suffix(".dylib").map_or_else(
					|| vec![directory.join(name)],
					|stem| {
						vec![
							directory.join(format!("{stem}.tbd")),
							directory.join(name),
							directory.join(format!("{stem}.a")),
						]
					},
				)
			})
			.find(|candidate| candidate.is_file())
			.ok_or_else(|| {
				invalid(format!(
					"native library {name} is absent from the emitted link search paths"
				))
			})?;
		let resolved = fs::canonicalize(&first).map_err(|error| io(&first, error))?;
		if &resolved != expected {
			return Err(invalid(format!(
				"native library {name} is shadowed by {}; Cargo's global link search paths would not select {}",
				first.display(),
				expected.display()
			)));
		}
	}
	Ok(())
}

#[cfg(test)]
mod tests {
	use super::*;
	use googletest::prelude::*;
	use std::ffi::OsString;

	/// A package as discovery would evaluate it, without running `CMake`.
	fn fixture_package(context: crate::NativeBuildContext) -> NativePackage {
		NativePackage {
			watched_inputs: BTreeSet::new(),
			target: context.target().to_owned(),
			profile: "Release".into(),
			context,
			prefix: PathBuf::from("/opt/quest"),
			version: "4.3.9".into(),
			mpi_enabled: false,
			subcommunicators_enabled: false,
			compiler: PathBuf::new(),
			compiler_invocation: PathBuf::new(),
			compiler_arguments: Vec::new(),
			implicit_link_dirs: Vec::new(),
			cmake: PathBuf::from("cmake"),
			dynamic_loader_libraries: Vec::new(),
			openmp_enabled: false,
			gpu_enabled: false,
			cuquantum_enabled: false,
			compiler_id: String::new(),
			compiler_version: String::new(),
			headers: crate::parser::HeaderContext::default(),
			library: PathBuf::from("/opt/quest/lib/libQuEST.so"),
			link_search_dirs: Vec::new(),
			framework_search_dirs: Vec::new(),
			link_libraries: Vec::new(),
			link_options: Vec::new(),
			runtime_library_dirs: Vec::new(),
			bridge_archive: None,
			build_directory: PathBuf::new(),
			mpi_probe: PathBuf::new(),
			exact_library_files: BTreeMap::new(),
		}
	}

	/// The environment a spawned child actually receives.
	#[cfg(unix)]
	fn spawned_environment(
		mut command: Command,
	) -> googletest::Result<BTreeMap<OsString, OsString>> {
		use std::os::unix::ffi::OsStringExt as _;
		let output = crate::run(command.arg("-0"))?;
		Ok(output
			.stdout
			.split(|byte| *byte == 0)
			.filter(|entry| !entry.is_empty())
			.map(|entry| {
				let split = entry
					.iter()
					.position(|byte| *byte == b'=')
					.unwrap_or(entry.len());
				let (name, value) = entry.split_at(split);
				(
					OsString::from_vec(name.to_vec()),
					OsString::from_vec(value.get(1..).unwrap_or_default().to_vec()),
				)
			})
			.collect())
	}

	#[cfg(unix)]
	#[gtest]
	fn rediscovery_command_carries_exactly_the_captured_environment_and_its_pins()
	-> googletest::Result<()> {
		let fixture = tempfile::tempdir()?;
		let mut request = crate::NativeBuildContext::for_tooling(fixture.path(), None)?.request();
		request.environment = BTreeMap::from([
			("PATH".into(), std::env::var_os("PATH").or_fail()?),
			(
				"CMAKE_PREFIX_PATH".into(),
				"/opt/mpi;/opt/other dependency".into(),
			),
			("LD_LIBRARY_PATH".into(), "/opt/module lib".into()),
		]);
		let mut package = fixture_package(request.clone().capture()?);
		package.prefix = PathBuf::from("/opt/quest prefix");
		package.compiler_invocation = PathBuf::from("/opt/toolchain/CC");
		let mut expected = request.environment.clone();
		expected.insert("QUEST_ROOT".into(), "/opt/quest prefix".into());
		expected.insert("CXX".into(), "/opt/toolchain/CC".into());
		expect_eq!(
			spawned_environment(package.rediscovery_command("env"))?,
			expected
		);

		// A compiler selected in the captured context is never replaced.
		request
			.environment
			.insert("CXX".into(), "selected-c++ -DWRAPPER=1".into());
		package.context = request.clone().capture()?;
		let mut expected = request.environment.clone();
		expected.insert("QUEST_ROOT".into(), "/opt/quest prefix".into());
		expect_eq!(
			spawned_environment(package.rediscovery_command("env"))?,
			expected
		);

		// Settings the caller adds afterwards survive.
		let mut command = package.rediscovery_command("env");
		command.env("CARGO_BUILD_JOBS", "7");
		expected.insert("CARGO_BUILD_JOBS".into(), "7".into());
		expect_eq!(spawned_environment(command)?, expected);
		Ok(())
	}

	/// Cargo's view of `directives`: each metadata line becomes
	/// `DEP_<links>_<KEY>` for immediate dependents, its value trimmed.
	fn dependent_environment(links: &str, directives: &[String]) -> BTreeMap<String, OsString> {
		let envify = |name: &str| name.to_uppercase().replace('-', "_");
		directives
			.iter()
			.filter_map(|line| line.strip_prefix("cargo::metadata="))
			.filter_map(|pair| pair.split_once('='))
			.map(|(key, value)| {
				(
					format!("DEP_{}_{}", envify(links), envify(key)),
					value.trim_end().into(),
				)
			})
			.collect()
	}

	#[gtest]
	fn published_capabilities_round_trip_through_the_relay_to_a_dependent() -> googletest::Result<()>
	{
		let fixture = tempfile::tempdir()?;
		let mut package = fixture_package(crate::NativeBuildContext::capture(
			fixture.path(),
			"x86_64-unknown-linux-gnu",
			"x86_64-unknown-linux-gnu",
			false,
		)?);
		package.mpi_enabled = true;
		package.subcommunicators_enabled = true;
		package.link_options = vec!["-Wl,-rpath,/opt/mpi lib".into(), "-pthread".into()];
		package.runtime_library_dirs = vec![PathBuf::from("/opt/QuEST install/lib")];
		let expected = [
			"cargo::rustc-check-cfg=cfg(quest_native_mpi)",
			"cargo::rustc-cfg=quest_native_mpi",
			"cargo::rustc-link-arg=-Wl,-rpath,/opt/mpi lib",
			"cargo::rustc-link-arg=-pthread",
			"cargo::rustc-link-arg=-Wl,--enable-new-dtags",
			"cargo::rustc-link-arg=-Wl,-rpath,/opt/QuEST install/lib",
		]
		.map(str::to_owned)
		.to_vec();

		let published = package.capability_publication()?;
		expect_eq!(&published[..expected.len()], expected.as_slice());
		let quest = dependent_environment("QuEST", &published);
		let relayed = crate::relay::relay_directives(|name| quest.get(name).cloned())?;
		expect_eq!(&relayed[..expected.len()], expected.as_slice());
		let dependent = dependent_environment("quest-rs", &relayed);
		expect_eq!(
			crate::relay::capability_directives(|name| dependent.get(name).cloned())?,
			expected
		);
		Ok(())
	}

	#[gtest]
	fn bridge_archive_directory_cannot_shadow_an_exact_native_library() -> googletest::Result<()> {
		let fixture = tempfile::tempdir().or_fail()?;
		let bridge = fixture.path().join("bridge");
		let native = fixture.path().join("native");
		fs::create_dir_all(&bridge).or_fail()?;
		fs::create_dir_all(&native).or_fail()?;
		fs::write(bridge.join("libsame.so"), "shadow").or_fail()?;
		let library = native.join("libsame.so");
		fs::write(&library, "selected").or_fail()?;
		let mut package = fixture_package(crate::NativeBuildContext::capture(
			fixture.path(),
			"x86_64-unknown-linux-gnu",
			"x86_64-unknown-linux-gnu",
			false,
		)?);
		package.prefix = fixture.path().to_owned();
		package.library.clone_from(&library);
		package.link_search_dirs = vec![native];
		package.bridge_archive = Some(bridge.join("libquest_bridge.a"));
		package.exact_library_files =
			BTreeMap::from([("libsame.so".to_owned(), library.canonicalize().or_fail()?)]);
		expect_that!(package.validate_link_search().is_err(), eq(true));
		package.bridge_archive = None;
		package.validate_link_search().or_fail()?;
		Ok(())
	}
	#[gtest]
	fn darwin_archive_in_earlier_search_directory_cannot_shadow_selected_dylib()
	-> googletest::Result<()> {
		let fixture = tempfile::tempdir()?;
		let earlier = fixture.path().join("earlier");
		let selected = fixture.path().join("selected");
		fs::create_dir_all(&earlier)?;
		fs::create_dir_all(&selected)?;
		fs::write(earlier.join("libsame.7.a"), "archive")?;
		let dylib = selected.join("libsame.7.dylib");
		fs::write(&dylib, "selected")?;
		expect_true!(
			validate_library_resolution(
				&[earlier, selected],
				&BTreeMap::from([("libsame.7.dylib".into(), dylib.canonicalize()?)])
			)
			.is_err()
		);
		Ok(())
	}
	#[gtest]
	fn darwin_text_stub_beside_selected_dylib_is_rejected() -> googletest::Result<()> {
		let fixture = tempfile::tempdir()?;
		let dylib = fixture.path().join("libsame.7.dylib");
		fs::write(&dylib, "selected")?;
		fs::write(fixture.path().join("libsame.7.tbd"), "shadow")?;
		expect_true!(
			validate_library_resolution(
				&[fixture.path().to_owned()],
				&BTreeMap::from([("libsame.7.dylib".into(), dylib.canonicalize()?)])
			)
			.is_err()
		);
		Ok(())
	}
	#[gtest]
	fn darwin_runtime_paths_are_unique_across_evaluated_and_direct_options()
	-> googletest::Result<()> {
		let evaluated = vec![
			"-Wl,-rpath,/opt/quest/lib".into(),
			"-pthread".into(),
			"-Wl,-rpath,/opt/other/lib".into(),
			"-pthread".into(),
			"-Wl,-rpath,/opt/quest/lib".into(),
		];
		let directories = vec![
			PathBuf::from("/opt/quest/lib"),
			PathBuf::from("/opt/omp/lib"),
		];
		expect_eq!(
			runtime_options("aarch64-apple-darwin", &evaluated, &directories)?,
			vec![
				"-Wl,-rpath,/opt/quest/lib",
				"-pthread",
				"-Wl,-rpath,/opt/other/lib",
				"-pthread",
				"-Wl,-rpath,/opt/omp/lib"
			]
		);
		let linux = runtime_options("x86_64-unknown-linux-gnu", &evaluated, &directories)?;
		expect_eq!(&linux[..evaluated.len()], evaluated.as_slice());
		expect_eq!(
			&linux[evaluated.len()..],
			&[
				"-Wl,--enable-new-dtags",
				"-Wl,-rpath,/opt/quest/lib:/opt/omp/lib"
			]
		);
		Ok(())
	}
}
