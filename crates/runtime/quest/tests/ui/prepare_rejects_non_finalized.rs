use quest::{BoundRegion, Environment, Program, QuantumRegion, Verified};

fn reject_region(env: &Environment, region: QuantumRegion) {
	let _ = env.prepare(region);
}

fn reject_bound(env: &Environment, bound: BoundRegion) {
	let _ = env.prepare(bound);
}

fn reject_verified(env: &Environment, verified: Program<Verified>) {
	let _ = env.prepare(verified);
}

fn main() {}
