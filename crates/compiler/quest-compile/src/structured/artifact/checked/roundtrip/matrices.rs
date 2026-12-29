use super::*;
use crate::{ArtifactError, BoundGate, MatrixPolicy, NumericalOperator};
use num_complex::Complex64;
use quest_language::{
	matrix::MatrixStorage,
	vm::{ChannelHandler, InterpreterLimits, MatrixHandler},
};

#[derive(Default)]
struct Requests(Vec<(MatrixStorage, Option<u64>)>);

impl QuantumBackend for Requests {
	type Error = io::Error;
	const MATRIX: Option<MatrixHandler<Self>> = Some(|backend, request| {
		let x = request.matrix.view();
		if request.targets != [0]
			|| !request.controls.is_empty()
			|| request.adjoint
			|| x.nrows() != 2
			|| (0..2).any(|r| {
				(0..2).any(|c| {
					x[(r, c)]
						!= if r == c {
							Complex64::ZERO
						} else {
							Complex64::ONE
						}
				})
			}) {
			return Err(io::Error::other("expected an ordinary X matrix"));
		}
		backend.0.push((request.matrix.storage(), None));
		Ok(())
	});
	const CHANNEL: Option<ChannelHandler<Self>> = Some(|backend, request| {
		let [op] = request.channel.operators() else {
			return Err(io::Error::other("expected single operator"));
		};
		if !request.targets.is_empty() || op.dimension() != 1 || op.view()[(0, 0)] != Complex64::ONE
		{
			return Err(io::Error::other("expected scalar identity"));
		}
		backend
			.0
			.push((op.storage(), Some(request.channel.tolerance().to_bits())));
		Ok(())
	});
	fn apply_gate(&mut self, _: GateRequest<'_>) -> io::Result<()> {
		Err(io::Error::other("unexpected gate"))
	}
	fn measure(&mut self, _: usize) -> io::Result<bool> {
		Err(io::Error::other("unexpected measure"))
	}
	fn reset(&mut self, _: usize) -> io::Result<()> {
		Err(io::Error::other("unexpected reset"))
	}
	fn barrier(&mut self, _: &[usize]) -> io::Result<()> {
		Err(io::Error::other("unexpected barrier"))
	}
}

fn pairs(channel: bool, shared: bool, count: usize) -> Result<String> {
	let policy = MatrixPolicy::default();
	let make = || -> Result<NumericalOperator> {
		if channel {
			Ok(NumericalOperator::from_fn(1, policy, |_, _| {
				Complex64::ONE
			})?)
		} else {
			Ok(BoundGate::X.matrix(policy)?)
		}
	};
	let mut builder = ProgramBuilder::new()?;
	let wire = [builder.qubit("q", 1)?];
	let first = make()?;
	for index in 0..count {
		let m = if shared || index == 0 {
			first.clone()
		} else {
			make()?
		};
		if channel {
			builder.channel(vec![m], &[], -0.0, policy)?;
		} else {
			builder.matrix(m, &wire, &[])?;
		}
	}
	let limits = ArtifactLimits::default();
	let (original, _) = builder.into_invocation(limits.compile)?;
	let (source, edit) = original.specialize(&RunInputs::default(), true, limits.compile)?;
	verify_ne!(original.verified().snapshot(), source.verified().snapshot())?;
	let (path, dispatch) = prepare(&source)?;
	let mut export = Export::new(&source, &path, &dispatch);
	export.specializations = std::slice::from_ref(&edit);
	Ok(export.save(limits, 8)?)
}

#[gtest]
fn only_live_matrix_allocations_and_the_largest_gram_buffer_consume_matrix_bytes() -> Result<()> {
	for (channel, shared, count, needed) in [
		(false, true, 2, 128usize),
		(false, false, 2, 256),
		(false, false, 4, 512),
		(true, true, 2, 128),
		(true, false, 2, 192),
	] {
		let mut encoded = pairs(channel, shared, count)?;
		for _ in 0..2 {
			let read = |matrix_bytes| {
				load(
					&encoded,
					ArtifactLimits {
						matrix_bytes,
						..ArtifactLimits::default()
					},
					8,
				)
			};
			verify_true!(matches!(
				read(needed.checked_sub(1).or_fail()?),
				Err(ArtifactError::Budget)
			))?;
			if count == 4 {
				verify_true!(matches!(read(400), Err(ArtifactError::Budget)))?;
			}
			let loaded = read(needed)?;
			let mut expected = Requests::default();
			let mut actual = Requests::default();
			let inputs = RunInputs::default();
			let limits = InterpreterLimits::default();
			let original = loaded.source.original().verified().runnable().or_fail()?;
			let current = loaded.source.verified().runnable().or_fail()?;
			let output = direct::run(original, &mut expected, &inputs, limits)?;
			verify_eq!(
				direct::run_prepared(current, &loaded.dispatch, &mut actual, &inputs, limits)?,
				output
			)?;
			verify_eq!(expected.0, actual.0)?;
			verify_eq!(actual.0.len(), count)?;
			let mut matrices = std::collections::BTreeSet::new();
			for (matrix, tolerance) in actual.0 {
				verify_eq!(tolerance, channel.then_some((-0.0f64).to_bits()))?;
				matrices.insert(matrix);
			}
			verify_eq!(matrices.len(), if shared { 1 } else { count })?;
			encoded = resave(&loaded)?;
		}
	}
	Ok(())
}
