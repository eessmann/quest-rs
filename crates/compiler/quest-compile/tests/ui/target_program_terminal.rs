use quest_compile::prelude::*;
use quest_compile::{ArtifactLimits, Staged, TargetProgram};

fn reject(program: TargetProgram) {
	let _ = program.export_compiled(ArtifactLimits::default());
}

fn reject_portable(program: TargetProgram) {
	let _ = program.optimize_portable();
}

fn reject_staged(program: TargetProgram) {
	let _ = Staged::new(program);
}

fn main() {}
