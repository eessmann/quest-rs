fn main() -> Result<(), quest_build::BuildError> {
	println!("cargo::rerun-if-changed=build.rs");
	if std::env::var_os("CARGO_FEATURE_QUANTUM").is_some() {
		quest_build::emit_native_capabilities()?;
	}
	Ok(())
}
