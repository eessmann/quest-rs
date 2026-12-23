//! Two bindings share a pure H decomposition. Each owner admits a native X pair.
use quest::{
	Angle, Complex64, Environment, Gate, MatrixPolicy, NumericalOperator, PreparedProgram, Program,
	QuantumRegionBuilder, dispatch_recipe::GateRecipeLibrary,
};

/// # Errors
/// Returns the first failure building, binding or preparing a circuit.
pub fn prepare_pair<'env>(
	env: &'env Environment,
	library: &mut GateRecipeLibrary,
	a: f64,
	b: f64,
) -> quest::Result<[PreparedProgram<'env>; 2]> {
	let values = faer::Mat::from_fn(2, 2, |r, c| Complex64::new(f64::from(r != c), 0.));
	let x = NumericalOperator::from_view(&values, MatrixPolicy::default())?.admit_unitary(
		1e-12,
		MatrixPolicy::default(),
		64,
	)?;
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	let target = [builder.qubit(0)?];
	let theta = builder.parameter("theta")?;
	builder.gate(Gate::H, &target, &[])?;
	builder.gate(Gate::Rz(Angle::parameter(theta)?), &target, &[])?;
	builder.numerical(x, &target, &[])?;
	let region = builder.finish()?;
	let bind = |value| -> quest::Result<_> {
		Ok(Program::from_region(region.clone(), &[(theta, value)])?
			.verify()?
			.lower()?
			.plan()?)
	};
	let first = env.prepare_with_library(bind(a)?, library)?;
	let second = env.prepare_with_library(bind(b)?, library)?;
	Ok([first, second])
}

#[cfg(not(test))]
fn main() -> quest::Result<()> {
	use quest::{QubitCount, RunInputs, dispatch_recipe::RecipeLimits};

	let env = Environment::builder().build()?;
	let mut library = GateRecipeLibrary::new(RecipeLimits::new(100, 2, 4096)?);
	let [first, second] = prepare_pair(&env, &mut library, 0.25, -0.5)?;
	println!("Library holds {} bytes", library.retained_bytes());
	let mut state = env.state_vector(QubitCount::new(1)?)?;
	for (angle, mut owner) in [(-0.5, second), (0.25, first)] {
		state.init_zero()?;
		owner.run(&mut state, &RunInputs::default())?;
		println!(
			"θ = {angle}, {:?}, amplitudes {:?}",
			owner.preparation_report(),
			state.amplitudes(0, 2)?
		);
	}
	Ok(())
}
