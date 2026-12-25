//! Selector lists: the environment variables each discovery reads to choose
//! an installation or a toolchain.
use std::ffi::OsStr;

use crate::NativeBuildContext;

/// QuEST/CMake discovery's exact selector names, before the compiler-override
/// names derived from the target.
const QUEST_CMAKE: &[&str] = &[
	"QUEST_ROOT",
	// Obsolete selectors stay watched so that setting one fails the build.
	"QUEST_DIR",
	"QuEST_DIR",
	"QuEST_ROOT",
	"QUEST_NATIVE_CONFIG",
	"QUEST_RUNTIME_LIBRARY_PATH",
	"CMAKE_PREFIX_PATH",
	"CMAKE",
	"CMAKE_GENERATOR",
	"CMAKE_TOOLCHAIN_FILE",
	// CMake package dependencies and compiler lookup share this environment
	// across discovery, bridge compilation, and final-target build scripts.
	"CUDAToolkit_ROOT",
	"CUDATOOLKIT_ROOT",
	"CUDA_PATH",
	"CUQUANTUM_ROOT",
	"PATH",
	"CXX",
	"CXXFLAGS",
	"CC",
	"CFLAGS",
	"CPATH",
	"CPLUS_INCLUDE_PATH",
	"C_INCLUDE_PATH",
	"OBJC_INCLUDE_PATH",
	"LIBRARY_PATH",
	"COMPILER_PATH",
	"GCC_EXEC_PREFIX",
	"LDFLAGS",
	"PE_ENV",
	"LOADEDMODULES",
	"LMOD_FAMILY_COMPILER",
	"LMOD_FAMILY_MPI",
	"CRAYPE_VERSION",
	"CRAYPE_LINK_TYPE",
	"CRAY_CPU_TARGET",
	"CRAY_CPU_TARGETS",
	"CRAY_LD_LIBRARY_PATH",
	"CRAY_MPICH_DIR",
	"CRAYPE_DIR",
	"CRAY_CC",
	"CRAY_CXX",
	"CMAKE_BUILD_PARALLEL_LEVEL",
	"NUM_JOBS",
	"LD_LIBRARY_PATH",
	"LD_PRELOAD",
	"LD_AUDIT",
	"SDKROOT",
	"DYLD_LIBRARY_PATH",
	"DYLD_FALLBACK_LIBRARY_PATH",
	"DYLD_INSERT_LIBRARIES",
];

/// Module and programming-environment state that selects compilers and MPI.
const QUEST_CMAKE_FAMILIES: &[&str] = &["CRAY", "PE_", "LMOD_"];

/// The rsmpi probe shared with `mpi-sys`.
const RSMPI_MPI: &[&str] = &[
	"MPICC",
	"MPICH_CC",
	"MPI_PKG_CONFIG",
	"CRAY_MPICH_DIR",
	"CC",
	"CFLAGS",
	"CPPFLAGS",
	"BINDGEN_EXTRA_CLANG_ARGS",
	"PKG_CONFIG",
	"PKG_CONFIG_PATH",
	"PKG_CONFIG_LIBDIR",
];

/// Serial HDF5 selection shared with `hdf5-metno-sys`.
const SERIAL_HDF5: &[&str] = &[
	"HDF5_DIR",
	"HDF5_VERSION",
	"PKG_CONFIG",
	"PKG_CONFIG_PATH",
	"PKG_CONFIG_LIBDIR",
];

/// The selectors one discovery reads. Each list drives both that discovery's
/// rerun watches and the doctor's selection report.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Selectors {
	names: Vec<String>,
	families: &'static [&'static str],
}

impl Selectors {
	/// QuEST/CMake discovery for `target`: its exact names, the Cargo and `cc`
	/// compiler-override names it rejects, and the `CRAY*`, `PE_*` and
	/// `LMOD_*` families.
	#[must_use]
	pub fn quest_cmake(target: &str) -> Self {
		let mut names = QUEST_CMAKE
			.iter()
			.map(|name| (*name).to_owned())
			.collect::<Vec<_>>();
		for name in crate::compiler_override_variables(target) {
			if !names.contains(&name) {
				names.push(name);
			}
		}
		Self {
			names,
			families: QUEST_CMAKE_FAMILIES,
		}
	}

	/// The rsmpi MPI probe.
	#[must_use]
	pub fn rsmpi_mpi() -> Self {
		Self::exact(RSMPI_MPI)
	}

	/// Serial HDF5 discovery.
	#[must_use]
	pub fn serial_hdf5() -> Self {
		Self::exact(SERIAL_HDF5)
	}

	fn exact(names: &[&str]) -> Self {
		Self {
			names: names.iter().map(|name| (*name).to_owned()).collect(),
			families: &[],
		}
	}

	/// The exact selector names, in watch order.
	#[must_use]
	pub fn names(&self) -> &[String] {
		&self.names
	}

	/// Prefixes naming families of selectors, such as `CRAY`.
	#[must_use]
	pub const fn families(&self) -> &[&'static str] {
		self.families
	}

	/// Every selector in `context`, with its captured value: each exact name,
	/// set or unset, then each captured member of a family.
	#[must_use]
	pub fn selections<'a>(
		&self,
		context: &'a NativeBuildContext,
	) -> Vec<(String, Option<&'a OsStr>)> {
		self.watched(context)
			.into_iter()
			.map(|name| {
				let value = context.value(&name);
				(name, value)
			})
			.collect()
	}

	/// The variables to watch in `context`: each exact name, then each
	/// captured member of a family that is not already named.
	pub(crate) fn watched(&self, context: &NativeBuildContext) -> Vec<String> {
		let mut watched = self.names.clone();
		for name in context
			.environment
			.keys()
			.filter_map(|key| key.to_str())
			.filter(|name| self.families.iter().any(|family| name.starts_with(family)))
		{
			if !watched.iter().any(|watched| watched == name) {
				watched.push(name.to_owned());
			}
		}
		watched
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::NativeBuildContext;
	use googletest::prelude::*;
	use std::collections::{BTreeMap, BTreeSet};

	fn captured(environment: &[(&str, &str)]) -> googletest::Result<NativeBuildContext> {
		let fixture = tempfile::tempdir()?;
		let mut request = NativeBuildContext::for_tooling(fixture.path(), None)?.request();
		request.environment = environment
			.iter()
			.map(|(name, value)| ((*name).into(), (*value).into()))
			.collect::<BTreeMap<_, _>>();
		Ok(request.capture()?)
	}

	#[gtest]
	fn quest_cmake_watches_exactly_its_selector_list_and_captured_families()
	-> googletest::Result<()> {
		let context = captured(&[
			("CRAY_SELECTOR_FIXTURE", "cray"),
			("PE_SELECTOR_FIXTURE", "pe"),
			("LMOD_SELECTOR_FIXTURE", "lmod"),
			("PE_ENV", "GNU"),
			("UNRELATED_FIXTURE", "ignored"),
		])?;
		let selectors = Selectors::quest_cmake(context.target());
		let watched = context.environment_watches();
		let mut expected = selectors.names().to_vec();
		expected.extend(
			[
				"CRAY_SELECTOR_FIXTURE",
				"LMOD_SELECTOR_FIXTURE",
				"PE_SELECTOR_FIXTURE",
			]
			.map(str::to_owned),
		);
		expect_eq!(&watched, &expected);
		expect_eq!(
			watched.iter().collect::<BTreeSet<_>>().len(),
			watched.len(),
			"duplicate watches in {watched:?}"
		);
		// Names the doctor once omitted, and the compiler-override names.
		let target = context.target();
		for name in [
			"QUEST_ROOT".to_owned(),
			"QUEST_DIR".to_owned(),
			"CMAKE_PREFIX_PATH".to_owned(),
			"CMAKE".to_owned(),
			"PATH".to_owned(),
			"CXX".to_owned(),
			"CMAKE_TOOLCHAIN_FILE".to_owned(),
			"PE_ENV".to_owned(),
			"LD_LIBRARY_PATH".to_owned(),
			"SDKROOT".to_owned(),
			format!("CXX_{target}"),
			"HOST_CXXFLAGS".to_owned(),
			"CRATE_CC_NO_DEFAULTS".to_owned(),
		] {
			expect_that!(selectors.names(), contains(eq(&name)));
		}
		expect_that!(
			selectors.families(),
			elements_are![eq(&"CRAY"), eq(&"PE_"), eq(&"LMOD_")]
		);
		expect_that!(&watched, not(contains(eq("UNRELATED_FIXTURE"))));
		Ok(())
	}

	#[gtest]
	fn rsmpi_mpi_watches_exactly_its_selector_list() -> googletest::Result<()> {
		let context = captured(&[("CRAY_SELECTOR_FIXTURE", "cray")])?;
		let selectors = Selectors::rsmpi_mpi();
		expect_eq!(
			selectors
				.names()
				.iter()
				.map(String::as_str)
				.collect::<Vec<_>>(),
			vec![
				"MPICC",
				"MPICH_CC",
				"MPI_PKG_CONFIG",
				"CRAY_MPICH_DIR",
				"CC",
				"CFLAGS",
				"CPPFLAGS",
				"BINDGEN_EXTRA_CLANG_ARGS",
				"PKG_CONFIG",
				"PKG_CONFIG_PATH",
				"PKG_CONFIG_LIBDIR",
			]
		);
		expect_that!(selectors.families(), is_empty());
		expect_eq!(&selectors.watched(&context), selectors.names());
		Ok(())
	}

	#[gtest]
	fn serial_hdf5_watches_exactly_its_selector_list() -> googletest::Result<()> {
		let context = captured(&[("CRAY_SELECTOR_FIXTURE", "cray")])?;
		let selectors = Selectors::serial_hdf5();
		expect_eq!(
			selectors
				.names()
				.iter()
				.map(String::as_str)
				.collect::<Vec<_>>(),
			vec![
				"HDF5_DIR",
				"HDF5_VERSION",
				"PKG_CONFIG",
				"PKG_CONFIG_PATH",
				"PKG_CONFIG_LIBDIR",
			]
		);
		expect_that!(selectors.families(), is_empty());
		expect_eq!(&selectors.watched(&context), selectors.names());
		Ok(())
	}

	#[gtest]
	fn selections_report_captured_values_for_exact_names_and_families() -> googletest::Result<()> {
		let context = captured(&[
			("CMAKE_PREFIX_PATH", "/edited prefix"),
			("CRAY_SELECTOR_FIXTURE", "cray"),
		])?;
		let selections = Selectors::quest_cmake(context.target())
			.selections(&context)
			.into_iter()
			.collect::<BTreeMap<_, _>>();
		expect_that!(
			selections.get("CMAKE_PREFIX_PATH"),
			some(some(eq(&std::ffi::OsStr::new("/edited prefix"))))
		);
		expect_that!(
			selections.get("CRAY_SELECTOR_FIXTURE"),
			some(some(eq(&std::ffi::OsStr::new("cray"))))
		);
		expect_that!(selections.get("QUEST_ROOT"), some(none()));
		Ok(())
	}
}
