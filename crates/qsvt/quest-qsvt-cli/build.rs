fn main() -> Result<(), quest_build::BuildError> {
	println!("cargo::rustc-check-cfg=cfg(quest_native_mpi)");
	if std::env::var_os("CARGO_FEATURE_NATIVE").is_some() {
		quest_build::emit_native_capabilities()?;
	}
	quest_build::emit_serial_hdf5_runtime_paths()?;
	Ok(())
}
