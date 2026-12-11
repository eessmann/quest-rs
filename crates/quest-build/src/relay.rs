//! The capability relay (ADR-0018).
//!
//! Only `quest-sys` discovers. It publishes its capabilities and validated
//! runtime link arguments as Cargo metadata under `links = "QuEST"`, and
//! `quest` relays them under `links = "quest-rs"`. Cargo passes metadata only
//! to immediate dependents, so a dependent's build script reads
//! `DEP_QUEST_RS_*`, then `DEP_QUEST_*`, and never discovers again.
use std::env;
use std::ffi::OsString;

use crate::{Result, invalid};

/// Metadata prefixes in reading order: `quest`'s relay, then `quest-sys`.
const PREFIXES: &[&str] = &["DEP_QUEST_RS_", "DEP_QUEST_"];
const MPI_ENABLED: &str = "mpi_enabled";
const SUBCOMMUNICATORS_ENABLED: &str = "subcommunicators_enabled";
/// The runtime options, shell-quoted into one value: Cargo trims trailing
/// whitespace from metadata values, and arguments may contain spaces.
const RUNTIME_LINK_ARGS: &str = "runtime_link_args";
const KEYS: &[&str] = &[MPI_ENABLED, SUBCOMMUNICATORS_ENABLED, RUNTIME_LINK_ARGS];

/// The capabilities and runtime link arguments `quest-sys` discovered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Capabilities {
	pub(crate) mpi_enabled: bool,
	pub(crate) subcommunicators_enabled: bool,
	pub(crate) runtime_link_args: Vec<String>,
}

impl Capabilities {
	/// Read relayed metadata through `lookup`, without discovering.
	///
	/// # Errors
	/// Fails when neither prefix is present, or for incomplete or malformed values.
	fn read(mut lookup: impl FnMut(&str) -> Option<OsString>) -> Result<Self> {
		let variable = |prefix: &str, key: &str| format!("{prefix}{}", key.to_uppercase());
		let prefix = PREFIXES
			.iter()
			.copied()
			.find(|prefix| KEYS.iter().any(|key| lookup(&variable(prefix, key)).is_some()))
			.ok_or_else(|| {
				invalid(
					"no native QuEST capabilities reached this build script: neither DEP_QUEST_RS_* nor DEP_QUEST_* is set. Cargo passes build-script metadata only to immediate dependents, so add a direct dependency on `quest` (package `quest-rs`) to this package",
				)
			})?;
		let mut text = |key: &str| {
			let name = variable(prefix, key);
			lookup(&name)
				.ok_or_else(|| invalid(format!("{name} is missing from the relayed metadata")))?
				.into_string()
				.map_err(|_| invalid(format!("{name} is not UTF-8")))
				.map(|value| (name, value))
		};
		let mut flag = |key: &str| match text(key)? {
			(_, value) if value == "1" => Ok(true),
			(_, value) if value == "0" => Ok(false),
			(name, value) => Err(invalid(format!("{name}={value} is not 0 or 1"))),
		};
		let mpi_enabled = flag(MPI_ENABLED)?;
		let subcommunicators_enabled = flag(SUBCOMMUNICATORS_ENABLED)?;
		let (name, value) = text(RUNTIME_LINK_ARGS)?;
		let runtime_link_args = shlex::split(&value)
			.ok_or_else(|| invalid(format!("{name} is not a shell-quoted argument list")))?;
		Ok(Self {
			mpi_enabled,
			subcommunicators_enabled,
			runtime_link_args,
		})
	}

	/// The check-cfg, cfg and link-argument directives for the emitting
	/// package's own targets.
	pub(crate) fn directives(&self) -> Vec<String> {
		let mut directives = vec!["cargo::rustc-check-cfg=cfg(quest_native_mpi)".to_owned()];
		if self.mpi_enabled && self.subcommunicators_enabled {
			directives.push("cargo::rustc-cfg=quest_native_mpi".to_owned());
		}
		directives.extend(
			self.runtime_link_args
				.iter()
				.map(|argument| format!("cargo::rustc-link-arg={argument}")),
		);
		directives
	}

	/// The metadata directives that publish these capabilities under the
	/// emitting package's `links` key.
	///
	/// # Errors
	/// Rejects arguments that one metadata line cannot carry.
	pub(crate) fn metadata(&self) -> Result<Vec<String>> {
		if let Some(argument) = self
			.runtime_link_args
			.iter()
			.find(|argument| argument.contains(['\n', '\r']))
		{
			return Err(invalid(format!(
				"runtime link argument cannot be relayed on one line: {argument:?}"
			)));
		}
		let arguments = shlex::try_join(self.runtime_link_args.iter().map(String::as_str))
			.map_err(|error| {
				invalid(format!("runtime link arguments cannot be relayed: {error}"))
			})?;
		Ok(vec![
			format!(
				"cargo::metadata={MPI_ENABLED}={}",
				u8::from(self.mpi_enabled)
			),
			format!(
				"cargo::metadata={SUBCOMMUNICATORS_ENABLED}={}",
				u8::from(self.subcommunicators_enabled)
			),
			format!("cargo::metadata={RUNTIME_LINK_ARGS}={arguments}"),
		])
	}
}

/// The helper's pure core: directives for a dependent's own targets.
pub(crate) fn capability_directives(
	lookup: impl FnMut(&str) -> Option<OsString>,
) -> Result<Vec<String>> {
	Ok(Capabilities::read(lookup)?.directives())
}

/// `quest`'s pure core: its own directives, then the relayed metadata.
pub(crate) fn relay_directives(
	lookup: impl FnMut(&str) -> Option<OsString>,
) -> Result<Vec<String>> {
	let capabilities = Capabilities::read(lookup)?;
	let mut directives = capabilities.directives();
	directives.extend(capabilities.metadata()?);
	Ok(directives)
}

/// Emit `quest_native_mpi` and the runtime link arguments that `quest`
/// relays, from a build script that depends on `quest` directly. Never
/// discovers.
///
/// Call this from the build script of every package whose code reads
/// `cfg(quest_native_mpi)` or that builds final targets (binaries, tests,
/// examples, benches) linking `QuEST`: Cargo passes neither cfg values nor
/// link arguments to dependents.
///
/// # Errors
/// Fails when the build script has no direct dependency on `quest`, or for
/// malformed relayed metadata.
pub fn emit_native_capabilities() -> Result<()> {
	for directive in capability_directives(|name| env::var_os(name))? {
		println!("{directive}");
	}
	Ok(())
}

/// Relay `quest-sys`'s capabilities under the calling package's `links`
/// key, and emit them for its own targets. Only `quest`'s build script calls
/// this.
///
/// # Errors
/// Fails when `quest-sys`'s metadata is missing or malformed.
pub fn relay_native_capabilities() -> Result<()> {
	for directive in relay_directives(|name| env::var_os(name))? {
		println!("{directive}");
	}
	Ok(())
}

#[cfg(test)]
mod tests {
	use super::*;
	use googletest::prelude::*;
	use std::collections::BTreeMap;

	fn lookup(entries: &[(&str, &str)]) -> impl FnMut(&str) -> Option<OsString> {
		let entries = entries
			.iter()
			.map(|(name, value)| ((*name).to_owned(), OsString::from(value)))
			.collect::<BTreeMap<_, _>>();
		move |name| entries.get(name).cloned()
	}

	const CHECK_CFG: &str = "cargo::rustc-check-cfg=cfg(quest_native_mpi)";
	const CFG: &str = "cargo::rustc-cfg=quest_native_mpi";

	#[gtest]
	fn quest_relay_wins_over_quest_sys_metadata() -> googletest::Result<()> {
		let directives = capability_directives(lookup(&[
			("DEP_QUEST_RS_MPI_ENABLED", "1"),
			("DEP_QUEST_RS_SUBCOMMUNICATORS_ENABLED", "1"),
			("DEP_QUEST_RS_RUNTIME_LINK_ARGS", "-Wl,-rpath,/relayed"),
			("DEP_QUEST_MPI_ENABLED", "0"),
			("DEP_QUEST_SUBCOMMUNICATORS_ENABLED", "0"),
			("DEP_QUEST_RUNTIME_LINK_ARGS", "-Wl,-rpath,/direct"),
		]))?;
		expect_eq!(
			directives,
			vec![CHECK_CFG, CFG, "cargo::rustc-link-arg=-Wl,-rpath,/relayed"]
		);
		let directives = capability_directives(lookup(&[
			("DEP_QUEST_MPI_ENABLED", "0"),
			("DEP_QUEST_SUBCOMMUNICATORS_ENABLED", "0"),
			("DEP_QUEST_RUNTIME_LINK_ARGS", "-Wl,-rpath,/direct"),
		]))?;
		expect_eq!(
			directives,
			vec![CHECK_CFG, "cargo::rustc-link-arg=-Wl,-rpath,/direct"]
		);
		Ok(())
	}

	#[gtest]
	fn native_mpi_cfg_requires_both_capabilities() -> googletest::Result<()> {
		for (mpi, subcommunicators, enabled) in [
			("0", "0", false),
			("1", "0", false),
			("0", "1", false),
			("1", "1", true),
		] {
			let directives = capability_directives(lookup(&[
				("DEP_QUEST_RS_MPI_ENABLED", mpi),
				("DEP_QUEST_RS_SUBCOMMUNICATORS_ENABLED", subcommunicators),
				("DEP_QUEST_RS_RUNTIME_LINK_ARGS", ""),
			]))?;
			let mut expected = vec![CHECK_CFG];
			if enabled {
				expected.push(CFG);
			}
			expect_eq!(
				directives,
				expected,
				"mpi={mpi} subcommunicators={subcommunicators}"
			);
		}
		Ok(())
	}

	#[gtest]
	fn runtime_arguments_with_spaces_round_trip() -> googletest::Result<()> {
		let arguments = [
			"-Wl,-rpath,/opt/QuEST install/lib",
			"-Wl,--enable-new-dtags",
			"-Wl,-rpath,/opt/it's quoted",
		];
		let expected = arguments
			.iter()
			.map(|argument| format!("cargo::rustc-link-arg={argument}"))
			.collect::<Vec<_>>();
		let directives = capability_directives(lookup(&[
			("DEP_QUEST_MPI_ENABLED", "0"),
			("DEP_QUEST_SUBCOMMUNICATORS_ENABLED", "0"),
			(
				"DEP_QUEST_RUNTIME_LINK_ARGS",
				r#"'-Wl,-rpath,/opt/QuEST install/lib' -Wl,--enable-new-dtags "-Wl,-rpath,/opt/it's quoted""#,
			),
		]))?;
		expect_eq!(&directives[1..], expected.as_slice());

		// What quest relays decodes to the same arguments.
		let relayed = relay_directives(lookup(&[
			("DEP_QUEST_MPI_ENABLED", "0"),
			("DEP_QUEST_SUBCOMMUNICATORS_ENABLED", "0"),
			(
				"DEP_QUEST_RUNTIME_LINK_ARGS",
				r#"'-Wl,-rpath,/opt/QuEST install/lib' -Wl,--enable-new-dtags "-Wl,-rpath,/opt/it's quoted""#,
			),
		]))?;
		let value = relayed
			.iter()
			.find_map(|line| line.strip_prefix("cargo::metadata=runtime_link_args="))
			.or_fail()?;
		expect_that!(
			shlex::split(value),
			some(eq(&arguments.map(str::to_owned).to_vec()))
		);
		Ok(())
	}

	#[gtest]
	fn malformed_or_incomplete_metadata_fails() -> googletest::Result<()> {
		for entries in [
			&[
				("DEP_QUEST_RS_MPI_ENABLED", "yes"),
				("DEP_QUEST_RS_SUBCOMMUNICATORS_ENABLED", "0"),
				("DEP_QUEST_RS_RUNTIME_LINK_ARGS", ""),
			][..],
			&[
				("DEP_QUEST_RS_MPI_ENABLED", "1"),
				("DEP_QUEST_RS_SUBCOMMUNICATORS_ENABLED", "1"),
				(
					"DEP_QUEST_RS_RUNTIME_LINK_ARGS",
					"'-Wl,-rpath,/opt/unterminated",
				),
			][..],
			&[("DEP_QUEST_RS_MPI_ENABLED", "1")][..],
		] {
			expect_true!(
				capability_directives(lookup(entries)).is_err(),
				"admitted {entries:?}"
			);
		}
		Ok(())
	}

	#[gtest]
	fn missing_relay_asks_for_a_direct_quest_dependency() -> googletest::Result<()> {
		let error = capability_directives(lookup(&[("DEP_OTHER_MPI_ENABLED", "1")]))
			.err()
			.or_fail()?;
		expect_that!(
			error.to_string(),
			contains_substring("add a direct dependency on `quest`")
		);
		Ok(())
	}
}
