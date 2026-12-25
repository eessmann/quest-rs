// Relay quest-sys's discovered capabilities to this package's dependents;
// never discover again (ADR-0018).
fn main() -> Result<(), quest_build::BuildError> {
	println!("cargo::rerun-if-changed=build.rs");
	quest_build::relay_native_capabilities()
}
