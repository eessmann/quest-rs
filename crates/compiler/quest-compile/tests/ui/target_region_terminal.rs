use quest_compile::prelude::*;
use quest_compile::{Staged, TargetRegion};

fn reject_plan(region: TargetRegion) {
	let _ = region.plan();
}

fn reject_portable(region: TargetRegion) {
	let _ = region.optimize_portable();
}

fn reject_staged(region: TargetRegion) {
	let _ = Staged::new(region);
}

fn main() {}
