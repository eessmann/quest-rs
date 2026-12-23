//! Preparation includes admission and allocation. Cloning, seeding and teardown are untimed.
use super::{
	BatchSize, Criterion, Duration, Environment, Instant, QubitCount, RunInputs, black_box, checked,
};
use quest::dispatch_recipe::GateRecipeLibrary;
#[path = "../../examples/support/reuse.rs"]
mod workloads;

pub fn measure(
	criterion: &mut Criterion,
	env: &Environment,
) -> Result<(), Box<dyn std::error::Error>> {
	let mut state = env.state_vector(QubitCount::new(3)?)?;
	println!("deployment={:?}", state.deployment());
	let inputs = RunInputs::default();
	let baseline = env.allocated_bytes();
	for case in workloads::cases()? {
		let setup = || checked(case.setup(|plan, store| env.prepare_with_library(plan, store)));
		let prepare = |(plan, mut library): (_, Option<GateRecipeLibrary>)| {
			let owner = match &mut library {
				Some(store) => env.prepare_with_library(plan, store)?,
				None => env.prepare(plan)?,
			};
			Ok::<_, quest::Error>((owner, library))
		};
		let (mut prepared, library) = prepare(setup())?;
		state.init_plus()?;
		prepared.run(&mut state, &inputs)?;
		case.check_amplitudes(0, &state.amplitudes(0, 8)?)?;
		let report = prepared.preparation_report();
		case.check_storage(
			report,
			library.as_ref(),
			env.allocated_bytes().checked_sub(baseline),
		)?;
		println!(
			"{} {report:?} library_bytes={}",
			case.name,
			library
				.as_ref()
				.map_or(0, GateRecipeLibrary::retained_bytes)
		);
		criterion.bench_function(&format!("runtime/reuse_run_{}", case.name), |b| {
			b.iter_custom(|iterations| {
				let mut elapsed = Duration::ZERO;
				for _ in 0..iterations {
					checked(state.init_plus());
					let start = Instant::now();
					let result = prepared.run(&mut state, &inputs);
					elapsed = elapsed.saturating_add(start.elapsed());
					black_box(checked(result));
				}
				elapsed
			});
		});
		drop((prepared, library));
		criterion.bench_function(&format!("runtime/reuse_prepare_{}", case.name), |b| {
			b.iter_batched(
				setup,
				|input| black_box(checked(prepare(input))),
				BatchSize::PerIteration,
			);
		});
		if env.allocated_bytes() != baseline {
			return Err(format!("{} did not restore the ledger", case.name).into());
		}
	}
	Ok(())
}
