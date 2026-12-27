//! Structured caller admission while its source and checked program are both live.
use super::{Builder, CompileLimits, GateKind, SemanticError};
use crate::{
	routine::link::Linked,
	ssa::Captures,
	syntax,
	vm::{GateRequest, InterpreterLimits, QuantumBackend, RunInputs, direct},
};
use googletest::prelude::*;
use std::io;

fn caller(
	gates: &[GateKind],
	limits: CompileLimits,
) -> Result<(syntax::Module, Linked), SemanticError> {
	let mut builder = Builder::new()?;
	let q = builder.qubit("q", 1)?;
	for &gate in gates {
		builder.gate(gate, &[], std::slice::from_ref(&q))?;
	}
	builder.finish_structured(&Captures::default(), &[], limits)
}

struct Expected<'a>(std::slice::Iter<'a, GateKind>);
impl QuantumBackend for Expected<'_> {
	type Error = io::Error;

	fn apply_gate(&mut self, request: GateRequest<'_>) -> io::Result<()> {
		if self.0.next() != Some(&request.gate)
			|| request.targets != [0]
			|| !request.controls.is_empty()
			|| !request.parameters.is_empty()
			|| request.inverse
		{
			return Err(io::Error::other("unexpected gate request"));
		}
		Ok(())
	}

	fn measure(&mut self, _: usize) -> io::Result<bool> {
		Err(io::Error::other("unexpected measurement"))
	}
	fn reset(&mut self, _: usize) -> io::Result<()> {
		Err(io::Error::other("unexpected reset"))
	}
	fn barrier(&mut self, _: &[usize]) -> io::Result<()> {
		Err(io::Error::other("unexpected barrier"))
	}
}

fn exercise(gates: &[GateKind], limits: CompileLimits) -> Result<()> {
	// Start before the first builder allocation and keep both owners live.
	let mut result = None;
	let allocations = allocation_counter::measure(|| result = Some(caller(gates, limits)));
	let (_source, linked) = result.or_fail()??;
	verify_le!(
		usize::try_from(allocations.bytes_max)?,
		limits.storage_bytes
	)?;
	let mut expected = Expected(gates.iter());
	direct::run(
		linked.verified().runnable().or_fail()?,
		&mut expected,
		&RunInputs::default(),
		InterpreterLimits::default(),
	)?;
	verify_eq!(expected.0.len(), 0)
}

#[gtest]
fn default_storage_admits_the_complete_worker_input() -> Result<()> {
	let gates = vec![GateKind::H; 16_385];
	exercise(&gates, CompileLimits::default())
}

fn check_boundary(gates: &[GateKind]) -> Result<()> {
	use crate::diagnostic::ResourceKind;
	let defaults = CompileLimits::default();
	let limits = |storage_bytes| CompileLimits {
		storage_bytes,
		..defaults
	};
	let (mut low, mut high) = (0_usize, defaults.storage_bytes);
	while low < high {
		let middle = low.midpoint(high);
		if caller(gates, limits(middle)).is_ok() {
			high = middle;
		} else {
			low = middle.checked_add(1).or_fail()?;
		}
	}
	let short = high.checked_sub(1).or_fail()?;
	let error = caller(gates, limits(short)).err().or_fail()?;
	let usage = error.resource.or_fail()?;
	verify_eq!(usage.resource, ResourceKind::StorageBytes)?;
	verify_eq!(usage.limit.checked_add(1), Some(usage.requested))?;
	exercise(gates, limits(high))
}

#[gtest]
fn exact_storage_covers_peak_allocations_and_one_byte_less_rejects() -> Result<()> {
	use proptest::{
		collection::vec,
		sample::select,
		test_runner::{Config, RngAlgorithm, TestCaseError, TestRng, TestRunner},
	};
	let mut runner = TestRunner::new_with_rng(
		Config {
			failure_persistence: None,
			cases: 32,
			..Config::default()
		},
		TestRng::deterministic_rng(RngAlgorithm::ChaCha),
	);
	let gate = select(vec![GateKind::H, GateKind::X, GateKind::Z, GateKind::S]);
	runner.run(&vec(gate, 1..=32), |gates| {
		check_boundary(&gates).map_err(|error| TestCaseError::fail(error.to_string()))
	})?;
	Ok(())
}
