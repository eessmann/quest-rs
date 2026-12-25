use quest_compile::prelude::*;
use quest_compile::{FusedRegion, Staged};

fn reject_plan(region: FusedRegion) {
	let _ = region.plan();
}

fn reject_portable(region: FusedRegion) {
	let _ = region.optimize_portable();
}

fn reject_staged(region: FusedRegion) {
	let _ = Staged::new(region);
}

fn main() {}
