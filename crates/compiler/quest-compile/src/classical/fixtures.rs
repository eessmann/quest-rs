use googletest::Result;
use quest_language::{
	classical::{ScalarValue, Width},
	semantic::CompileLimits,
	ssa::linear::VerifiedProgram,
	vm::{ClassicalValue, GateRequest, QuantumBackend},
};
pub fn compile(source: &str) -> Result<VerifiedProgram> {
	let limits = CompileLimits::default();
	Ok(
		crate::Program::<crate::Constructed>::parse(source, "classical.qasm")?
			.verify()?
			.ssa()
			.clone()
			.into_linear(limits)?
			.verify(limits)?,
	)
}

#[derive(Default)]
pub struct Recorder(pub Vec<usize>);
impl QuantumBackend for Recorder {
	type Error = std::convert::Infallible;
	fn apply_gate(&mut self, request: GateRequest<'_>) -> std::result::Result<(), Self::Error> {
		self.0.extend_from_slice(request.targets);
		Ok(())
	}
	fn measure(&mut self, _: usize) -> std::result::Result<bool, Self::Error> {
		Ok(true)
	}
	fn reset(&mut self, _: usize) -> std::result::Result<(), Self::Error> {
		Ok(())
	}
	fn barrier(&mut self, _: &[usize]) -> std::result::Result<(), Self::Error> {
		Ok(())
	}
}
pub fn integer(i: i128) -> Result<ClassicalValue> {
	Ok(ClassicalValue::Scalar(ScalarValue::signed(
		Width::new(64)?,
		i,
	)?))
}
