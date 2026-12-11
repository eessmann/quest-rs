//! The parser argument list: one classification of the native frontend flags.
use std::fs;
use std::path::{Path, PathBuf};

use crate::{Result, invalid, io};

/// One native compile flag, classified once at discovery.
///
/// Validation and rendering both walk this classification, so the flags that
/// take a value are interpreted by one grammar.
#[derive(Clone, Debug, PartialEq, Eq)]
enum FrontendFlag {
	/// `-target`/`--target`: agrees with the native target, whose triple the
	/// parser receives once.
	Target(String),
	/// Darwin `-arch`: agrees with the native target.
	Arch(String),
	/// `-isysroot`/`--sysroot`: the evaluated sysroot, which the parser receives once.
	Sysroot(String),
	/// `-m32`/`-m64`: agrees with the native target's pointer width.
	PointerWidth { bits32: bool },
	/// A preprocessor or search option and its separate value.
	PreprocessorPair(String, String),
	/// A flag that changes the headers' language or ABI.
	LanguageAbi(String),
	/// Optimization, instrumentation, warning and other code generation flags.
	DroppedCodegen,
}

/// Preprocessor and search options whose value is the next argument.
const PREPROCESSOR_PAIRS: &[&str] = &[
	"-D",
	"-U",
	"-I",
	"-isystem",
	"-iquote",
	"-idirafter",
	"-include",
	"-imacros",
	"-F",
	"-iframework",
];

/// Flags that change the headers' language or ABI context.
const LANGUAGE_ABI_FLAGS: &[&str] = &[
	"-pthread",
	"-fopenmp",
	"-fopenmp-simd",
	"-fexceptions",
	"-fno-exceptions",
	"-frtti",
	"-fno-rtti",
	"-fpack-struct",
	"-fshort-enums",
	"-fshort-wchar",
	"-funsigned-char",
	"-fsigned-char",
	"-fPIC",
	"-fpic",
	"-fPIE",
	"-fpie",
	"-fms-extensions",
	"-fms-compatibility",
	"-nostdinc",
	"-nostdinc++",
];

/// Joined preprocessor options and valued language/ABI flags.
const LANGUAGE_ABI_PREFIXES: &[&str] = &[
	"-D",
	"-U",
	"-I",
	"-include",
	"-imacros",
	"-isystem",
	"-iquote",
	"-idirafter",
	"-iframework",
	"-F",
	"-std=",
	"-stdlib=",
	"-fpack-struct=",
	"-mmacosx-version-min=",
	"-miphoneos-version-min=",
	"-fopenmp=",
];

/// Native frontend flags, classified once at discovery.
#[derive(Clone, Debug, Default)]
pub(crate) struct FrontendFlags(Vec<FrontendFlag>);

impl FrontendFlags {
	/// Classify native compile flags.
	///
	/// # Errors
	/// Rejects architecture overrides and flags missing their value.
	pub(crate) fn classify(flags: &[String]) -> Result<Self> {
		let mut classified = Vec::new();
		let mut flags = flags.iter();
		while let Some(flag) = flags.next() {
			let mut value = || {
				flags
					.next()
					.cloned()
					.ok_or_else(|| invalid(format!("missing compile argument after {flag}")))
			};
			classified.push(match flag.as_str() {
				"-arch" => FrontendFlag::Arch(value()?),
				"-target" | "--target" => FrontendFlag::Target(value()?),
				"-isysroot" | "--sysroot" => FrontendFlag::Sysroot(value()?),
				"-m32" | "-m64" => FrontendFlag::PointerWidth {
					bits32: flag == "-m32",
				},
				pair if PREPROCESSOR_PAIRS.contains(&pair) => {
					FrontendFlag::PreprocessorPair(flag.clone(), value()?)
				}
				joined => classify_joined(joined)?,
			});
		}
		Ok(Self(classified))
	}

	/// Check that every flag agrees with the native target and evaluated sysroot.
	///
	/// # Errors
	/// Rejects a different target, architecture, pointer width or sysroot.
	pub(crate) fn validate(&self, target: &str, sysroot: Option<&Path>) -> Result<()> {
		for flag in &self.0 {
			match flag {
				FrontendFlag::Target(value) => {
					crate::probe::validate_compiler_target(target, value)?
				}
				FrontendFlag::Arch(value) => {
					let expected = match target {
						"aarch64-apple-darwin" => "arm64",
						"x86_64-apple-darwin" => "x86_64",
						_ => return Err(invalid("-arch compile option requires a Darwin target")),
					};
					if value != expected {
						return Err(invalid(
							"compile architecture differs from the native Cargo target",
						));
					}
				}
				FrontendFlag::Sysroot(value) => {
					let path = Path::new(value);
					if !path.is_absolute() {
						return Err(invalid("compile sysroot must be absolute"));
					}
					let canonical = fs::canonicalize(path).map_err(|error| io(path, error))?;
					if sysroot != Some(canonical.as_path()) {
						return Err(invalid("compile sysroot differs from the evaluated SDK"));
					}
				}
				FrontendFlag::PointerWidth { bits32 } => {
					let native32 = matches!(target.split('-').next(), Some("i686" | "armv7"));
					if *bits32 != native32 {
						return Err(invalid(
							"compile pointer width differs from the native Cargo target",
						));
					}
				}
				FrontendFlag::PreprocessorPair(..)
				| FrontendFlag::LanguageAbi(_)
				| FrontendFlag::DroppedCodegen => {}
			}
		}
		Ok(())
	}

	/// Append the flags a parser needs, in their native order.
	pub(crate) fn render(&self, arguments: &mut Vec<String>) {
		for flag in &self.0 {
			match flag {
				FrontendFlag::PreprocessorPair(flag, value) => {
					arguments.extend([flag.clone(), value.clone()]);
				}
				FrontendFlag::LanguageAbi(flag) => arguments.push(flag.clone()),
				FrontendFlag::Target(_)
				| FrontendFlag::Arch(_)
				| FrontendFlag::Sysroot(_)
				| FrontendFlag::PointerWidth { .. }
				| FrontendFlag::DroppedCodegen => {}
			}
		}
	}
}

/// `CMake`-evaluated C++ header context, classified at discovery.
#[derive(Clone, Debug, Default)]
pub(crate) struct HeaderContext {
	pub(crate) include_dirs: Vec<PathBuf>,
	/// Evaluated compiler implicit system includes (including the C++ library).
	pub(crate) implicit_include_dirs: Vec<PathBuf>,
	/// Evaluated sysroot (the Darwin SDK) shared by `CMake` and the parser.
	pub(crate) sysroot: Option<PathBuf>,
	pub(crate) system_include_dirs: Vec<PathBuf>,
	pub(crate) definitions: Vec<String>,
	/// `CMAKE_CXX_COMPILER_ARG1`, which precedes the target's definitions and
	/// flags in the native invocation.
	pub(crate) compiler_flags: FrontendFlags,
	pub(crate) frontend_flags: FrontendFlags,
}

impl HeaderContext {
	/// Check every classified flag against the native target and sysroot.
	///
	/// # Errors
	/// Rejects flags that diverge from the native context.
	pub(crate) fn validate(&self, target: &str) -> Result<()> {
		let sysroot = self.sysroot.as_deref();
		self.compiler_flags.validate(target, sysroot)?;
		self.frontend_flags.validate(target, sysroot)
	}

	/// The ordered argument list for a C/C++ frontend parsing the headers
	/// installed under `prefix` exactly as the native build compiled them.
	pub(crate) fn parser_arguments(&self, prefix: &Path, target: &str) -> Vec<String> {
		let include_root = prefix.join("include");
		let mut arguments = vec![
			format!("-I{}", include_root.display()),
			format!("-I{}", include_root.join("quest/include").display()),
		];
		self.compiler_flags.render(&mut arguments);
		for include in &self.include_dirs {
			if !self.system_include_dirs.contains(include) {
				arguments.push(format!("-I{}", include.display()));
			}
		}
		for include in &self.system_include_dirs {
			arguments.extend(["-isystem".to_owned(), include.display().to_string()]);
		}
		for include in &self.implicit_include_dirs {
			if !self.system_include_dirs.contains(include) {
				arguments.extend(["-isystem".to_owned(), include.display().to_string()]);
			}
		}
		for definition in &self.definitions {
			if definition.starts_with("-D") {
				arguments.push(definition.clone());
			} else {
				arguments.push(format!("-D{definition}"));
			}
		}
		self.frontend_flags.render(&mut arguments);
		arguments.extend(["-target".to_owned(), target.to_owned()]);
		if let Some(sysroot) = &self.sysroot {
			arguments.extend(["-isysroot".to_owned(), sysroot.display().to_string()]);
			let include = sysroot.join("usr/include");
			if include.is_dir() {
				arguments.extend(["-isystem".to_owned(), include.display().to_string()]);
			}
			let frameworks = sysroot.join("System/Library/Frameworks");
			if frameworks.is_dir() {
				arguments.extend(["-iframework".to_owned(), frameworks.display().to_string()]);
			}
		}
		arguments
	}
}

fn classify_joined(flag: &str) -> Result<FrontendFlag> {
	if let Some(value) = flag
		.strip_prefix("--target=")
		.or_else(|| flag.strip_prefix("-target="))
	{
		return Ok(FrontendFlag::Target(value.into()));
	}
	if let Some(value) = flag
		.strip_prefix("--sysroot=")
		.or_else(|| flag.strip_prefix("-isysroot"))
	{
		return Ok(FrontendFlag::Sysroot(value.into()));
	}
	if flag.starts_with("-Xarch_") {
		return Err(invalid(format!(
			"unsupported compile architecture override {flag}"
		)));
	}
	if flag.starts_with("-O") || flag.starts_with("-g") || flag == "-DNDEBUG" {
		return Ok(FrontendFlag::DroppedCodegen);
	}
	if LANGUAGE_ABI_FLAGS.contains(&flag)
		|| LANGUAGE_ABI_PREFIXES
			.iter()
			.any(|prefix| flag.starts_with(prefix))
	{
		return Ok(FrontendFlag::LanguageAbi(flag.into()));
	}
	Ok(FrontendFlag::DroppedCodegen)
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::link::split_flags;
	use googletest::prelude::*;
	use std::fs;

	enum Expected {
		Rejected,
		Dropped,
		Rendered(&'static [&'static str]),
	}

	fn walk(flags: &[String], target: &str, sysroot: &Path) -> crate::Result<Vec<String>> {
		let classified = FrontendFlags::classify(flags)?;
		classified.validate(target, Some(sysroot))?;
		let mut arguments = Vec::new();
		classified.render(&mut arguments);
		Ok(arguments)
	}

	#[gtest]
	fn each_frontend_flag_is_rejected_rendered_or_dropped() -> googletest::Result<()> {
		let fixture = tempfile::tempdir()?;
		let root = fixture.path().canonicalize()?;
		let sdk = root.join("macOS SDK");
		let other = root.join("other.sdk");
		fs::create_dir(&sdk)?;
		fs::create_dir(&other)?;
		let sdk_text = sdk.display().to_string();
		let other_text = other.display().to_string();
		let darwin = "aarch64-apple-darwin";
		let linux = "x86_64-unknown-linux-gnu";
		let cases: Vec<(&str, Vec<String>, Expected)> = vec![
			// Pointer width agrees with the native target, then the triple carries it.
			(linux, vec!["-m64".into()], Expected::Dropped),
			(linux, vec!["-m32".into()], Expected::Rejected),
			(
				"i686-unknown-linux-gnu",
				vec!["-m32".into()],
				Expected::Dropped,
			),
			(
				"i686-unknown-linux-gnu",
				vec!["-m64".into()],
				Expected::Rejected,
			),
			// Target, architecture and sysroot agree with the native context and
			// are rendered once, from the evaluated values, never repeated.
			(darwin, split_flags("-arch x86_64")?, Expected::Rejected),
			(
				darwin,
				split_flags("-target x86_64-apple-darwin")?,
				Expected::Rejected,
			),
			(
				darwin,
				split_flags("--target=x86_64-apple-darwin")?,
				Expected::Rejected,
			),
			(
				darwin,
				vec!["-isysroot".into(), other_text.clone()],
				Expected::Rejected,
			),
			(
				darwin,
				vec![format!("--sysroot={other_text}")],
				Expected::Rejected,
			),
			(darwin, split_flags("-arch arm64")?, Expected::Dropped),
			(
				darwin,
				split_flags("-target arm64-apple-darwin25.0.0")?,
				Expected::Dropped,
			),
			(
				darwin,
				split_flags("--target=aarch64-apple-darwin")?,
				Expected::Dropped,
			),
			(
				darwin,
				vec!["-isysroot".into(), sdk_text.clone()],
				Expected::Dropped,
			),
			(
				darwin,
				vec![format!("--sysroot={sdk_text}")],
				Expected::Dropped,
			),
			(
				darwin,
				vec![format!("-isysroot{sdk_text}")],
				Expected::Dropped,
			),
			(linux, split_flags("-arch x86_64")?, Expected::Rejected),
			(darwin, vec!["-Xarch_arm64".into()], Expected::Rejected),
			(darwin, vec!["-arch".into()], Expected::Rejected),
			(linux, vec!["-D".into()], Expected::Rejected),
			(
				darwin,
				vec![
					"-arch".into(),
					"arm64".into(),
					"-isysroot".into(),
					sdk_text.clone(),
					"-mmacosx-version-min=14.0".into(),
				],
				Expected::Rendered(&["-mmacosx-version-min=14.0"]),
			),
			// Preprocessor pairs keep paths with spaces as one value.
			(
				linux,
				[
					"-include",
					"/opt/module headers/config.h",
					"-imacros",
					"/opt/module headers/defines.h",
					"-iquote",
					"/opt/module headers",
					"-isystem",
					"/opt/module headers",
					"-U",
					"OLD_ABI",
					"-D",
					"NEW_ABI=1",
				]
				.map(str::to_owned)
				.to_vec(),
				Expected::Rendered(&[
					"-include",
					"/opt/module headers/config.h",
					"-imacros",
					"/opt/module headers/defines.h",
					"-iquote",
					"/opt/module headers",
					"-isystem",
					"/opt/module headers",
					"-U",
					"OLD_ABI",
					"-D",
					"NEW_ABI=1",
				]),
			),
			// Joined preprocessor and language/ABI flags are rendered unchanged.
			(
				linux,
				[
					"-include/opt/module/config.h",
					"-isystem/opt/module/include",
					"-imacros/opt/module/defines.h",
					"-fpack-struct",
					"-U",
					"ABI_MODE",
					"-DABI_MODE=3",
					"-DRESTORED=1",
				]
				.map(str::to_owned)
				.to_vec(),
				Expected::Rendered(&[
					"-include/opt/module/config.h",
					"-isystem/opt/module/include",
					"-imacros/opt/module/defines.h",
					"-fpack-struct",
					"-U",
					"ABI_MODE",
					"-DABI_MODE=3",
					"-DRESTORED=1",
				]),
			),
			// Native codegen, instrumentation and warning flags never reach the parser.
			(
				linux,
				[
					"-O3",
					"-g",
					"-DNDEBUG",
					"-march=native",
					"-mtune=generic",
					"-flto=auto",
					"-fno-fat-lto-objects",
					"-Werror",
					"-fopenmp",
					"-pthread",
					"-fno-exceptions",
					"-DABI_MODE=1",
				]
				.map(str::to_owned)
				.to_vec(),
				Expected::Rendered(&["-fopenmp", "-pthread", "-fno-exceptions", "-DABI_MODE=1"]),
			),
			(
				linux,
				["-O2", "-march=native", "-flto=auto", "-Werror"]
					.map(str::to_owned)
					.to_vec(),
				Expected::Dropped,
			),
		];
		for (target, flags, expected) in cases {
			let result = walk(&flags, target, &sdk);
			match expected {
				Expected::Rejected => {
					expect_true!(result.is_err(), "admitted {flags:?} for {target}");
				}
				Expected::Dropped => {
					expect_that!(result, ok(is_empty()), "{flags:?} for {target}");
				}
				Expected::Rendered(rendered) => {
					expect_that!(
						result,
						ok(eq(&rendered
							.iter()
							.map(|flag| (*flag).to_owned())
							.collect::<Vec<_>>())),
						"{flags:?} for {target}"
					);
				}
			}
		}
		Ok(())
	}
}
