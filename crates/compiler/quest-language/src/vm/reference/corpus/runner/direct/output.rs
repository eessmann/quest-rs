//! The caller owns direct results and can retain a copy of frozen results.
use super::*;

const RANK: usize = 16_384;

#[gtest]
fn deep_outputs_outlive_the_closed_program_on_a_small_stack() -> Result<()> {
	std::thread::Builder::new()
		.stack_size(512 * 1024)
		.spawn(|| deep_outputs().map_err(|error| error.to_string()))?
		.join()
		.map_err(|_| io::Error::other("output thread failed"))?
		.map_err(io::Error::other)?;
	Ok(())
}

fn deep_program() -> Result<VerifiedRoutineProgram> {
	// Reuse one checked index on every axis. The store makes the output
	// definitely assigned without a source expression per dimension.
	let initial = source("qubit q; output array[int,1] a; a[0]=7;")?;
	let mut table = initial.program().clone();
	for slot in &mut table.slots {
		if let Type::Array { dimensions, .. } = &mut slot.ty {
			dimensions.resize(RANK, 1);
		}
	}
	for item in table
		.blocks
		.iter_mut()
		.flat_map(|block| &mut block.instructions)
	{
		if let crate::ssa::InstructionKind::Store { place, .. } = &mut item.kind {
			place
				.indices
				.resize(RANK, *place.indices.first().or_fail()?);
		}
	}
	Ok(table.verify(CompileLimits::default())?)
}

fn deep_outputs() -> Result<()> {
	let verified = deep_program()?;
	let run = verified.runnable().or_fail()?;
	let dispatch = direct::prepared::prepare_dispatch(run, InterpreterLimits::default())?;
	let limits = InterpreterLimits {
		storage_bytes: direct::runtime_storage(run, 1).or_fail()?,
		call_frames: 1,
		steps: 8,
	};
	let execute = |limit| direct::run(run, &mut Observer::default(), &RunInputs::default(), limit);
	let close = |limit, allowance| dispatch.close(limit, allowance, Observer::MATRIX, |_| {});
	let short = InterpreterLimits {
		storage_bytes: limits.storage_bytes.checked_sub(1).or_fail()?,
		..limits
	};
	verify_true!(matches!(
		execute(short).err().or_fail()?.cause,
		RuntimeCause::StorageLimit
	))?;
	verify_true!(matches!(
		close(short, usize::MAX).err().or_fail()?.cause,
		RuntimeCause::StorageLimit
	))?;
	let cutoff = InterpreterLimits { steps: 7, ..limits };
	let direct = execute(cutoff).err().or_fail()?;
	let closed = close(cutoff, usize::MAX).err().or_fail()?;
	verify_true!(matches!(direct.cause, RuntimeCause::StepLimit))?;
	verify_true!(matches!(closed.cause, RuntimeCause::StepLimit))?;
	verify_eq!(
		(
			direct.block,
			direct.instruction,
			direct.span,
			direct.context
		),
		(
			closed.block,
			closed.instruction,
			closed.span,
			closed.context
		)
	)?;
	let mut result = None;
	let heap = allocation_counter::measure(|| result = Some(execute(limits)));
	let output = result.or_fail()??;
	verify_le!(usize::try_from(heap.bytes_max)?, limits.storage_bytes)?;
	verify_eq!(output.steps, 8)?;
	verify_eq!(output.completed_measurements, 0)?;
	verify_eq!(output.completed_resets, 0)?;
	verify_eq!(output.allocated_qubits, 1)?;
	verify_eq!(output.outputs.len(), 1)?;
	let mut frozen = None;
	let heap = allocation_counter::measure(|| frozen = Some(close(limits, usize::MAX)));
	let plan = frozen.or_fail()??;
	verify_le!(usize::try_from(heap.bytes_max)?, plan.peak_bytes())?;
	verify_le!(usize::try_from(heap.bytes_current)?, plan.retained_bytes())?;
	verify_eq!(plan.output(), &output)?;
	let peak = plan.peak_bytes();
	let mut retained = None;
	let copy = allocation_counter::measure(|| retained = Some(plan.output().clone()));
	verify_le!(
		usize::try_from(copy.bytes_max)?,
		dispatch.output_storage().or_fail()?
	)?;
	verify_eq!(copy.bytes_total, u64::try_from(copy.bytes_current)?)?;
	let released = allocation_counter::measure(|| drop(plan));
	verify_eq!(
		released.bytes_current.checked_neg(),
		Some(heap.bytes_current)
	)?;
	verify_eq!(released.count_total, 0)?;
	let mut retained = retained.or_fail()?;
	verify_eq!(retained, output)?;
	let released = allocation_counter::measure(|| drop(output));
	verify_eq!(released.count_total, 0)?;
	let mut value = retained.outputs.remove("a").or_fail()?;
	let diagnostic = format!("{value:#?}");
	verify_eq!(diagnostic.matches("Array([").count(), RANK)?;
	verify_eq!(diagnostic.matches("])").count(), RANK)?;
	for _ in 0..RANK {
		let mut elements = value.into_array().ok().or_fail()?;
		verify_eq!(elements.len(), 1)?;
		value = elements.pop().or_fail()?;
	}
	verify_eq!(value.into_array().err().or_fail()?, int(7)?)?;
	let short = peak.checked_sub(1).or_fail()?;
	let mut error = None;
	let refused_heap = allocation_counter::measure(|| error = close(limits, short).err());
	verify_eq!(refused_heap.bytes_current, 0)?;
	let refused = error.or_fail()?;
	verify_true!(matches!(refused.cause, RuntimeCause::StorageLimit))?;
	verify_eq!(close(limits, peak)?.output().steps, 8)
}

#[gtest]
fn pretty_diagnostics_keep_small_arrays_indented_and_deep_arrays_compact() -> Result<()> {
	let empty = ClassicalValue::Array(vec![]);
	let row = ClassicalValue::Array(vec![empty]);
	verify_eq!(
		format!("{row:#?}"),
		"Array(\n    [\n        Array(\n            [],\n        ),\n    ],\n)"
	)?;
	let flag = ScalarValue::boolean(false);
	let mut tree = ClassicalValue::Array(vec![row, ClassicalValue::Scalar(flag)]);
	let mut expected = format!("Array([Array([Array([])]), Scalar({flag:?})])");
	for _ in 0..32 {
		tree = ClassicalValue::Array(vec![tree]);
		expected = format!("Array([{expected}])");
	}
	verify_eq!(format!("{tree:?}"), expected)?;
	verify_eq!(format!("{tree:#?}"), expected)
}

#[gtest]
fn closed_and_direct_branches_preserve_order_signed_zero_and_bit_width() -> Result<()> {
	use proptest::test_runner::{Config, RngAlgorithm, TestCaseError, TestRng, TestRunner};
	check_rows(&[(2, -5), (0, 9)])?;
	let mut runner = TestRunner::new_with_rng(
		Config {
			cases: 64,
			failure_persistence: None,
			..Config::default()
		},
		TestRng::deterministic_rng(RngAlgorithm::ChaCha),
	);
	let rows = proptest::collection::vec((-80_i16..80, -80_i16..80), 1..=6);
	runner
		.run(&rows, |values| {
			check_rows(&values).map_err(|error| TestCaseError::fail(error.to_string()))
		})
		.map_err(|error| io::Error::other(error.to_string()))?;
	Ok(())
}

fn check_rows(expected: &[(i16, i16)]) -> Result<()> {
	use crate::classical::{FloatWidth, ScalarType};
	let data = expected
		.iter()
		.map(|(a, b)| format!("{{{{{a}.0, -0.0, {b}.0}}}}"))
		.collect::<Vec<_>>()
		.join(",");
	let program = source(&format!(
		r#"qubit q; output array[float[64],{},1,3] rows = {{{data}}}; output bit[5] mask = "01001";"#,
		expected.len()
	))?;
	let run = program.runnable().or_fail()?;
	let limits = InterpreterLimits::default();
	let dispatch = direct::prepared::prepare_dispatch(run, limits)?;
	let direct = direct::run(run, &mut Observer::default(), &RunInputs::default(), limits)?;
	let closed = dispatch.close(limits, usize::MAX, Observer::MATRIX, |_| {})?;
	let mut retained = None;
	let heap = allocation_counter::measure(|| retained = Some(closed.output().clone()));
	verify_eq!(heap.bytes_total, u64::try_from(heap.bytes_current)?)?;
	verify_le!(
		usize::try_from(heap.bytes_max)?,
		dispatch.output_storage().or_fail()?
	)?;
	let copy = retained.or_fail()?;
	drop(closed);
	verify_eq!(copy, direct)?;
	let ty = Type::Array {
		element: ScalarType::Float(FloatWidth::F64),
		dimensions: vec![expected.len(), 1, 3],
	};
	for result in [copy, direct] {
		let mask = result
			.outputs
			.get("mask")
			.and_then(ClassicalValue::as_scalar)
			.or_fail()?;
		verify_eq!(mask, &ScalarValue::bitstring("01001")?)?;
		let rows = result.outputs.get("rows").or_fail()?;
		verify_true!(rows.matches_type(&ty))?;
		for (row, &(a, b)) in rows.as_array().or_fail()?.iter().zip(expected) {
			let cells = row
				.as_array()
				.or_fail()?
				.first()
				.and_then(ClassicalValue::as_array)
				.or_fail()?;
			for (cell, number) in cells.iter().zip([f64::from(a), -0.0, f64::from(b)]) {
				verify_eq!(
					cell.as_scalar().or_fail()?.to_f64()?.to_bits(),
					number.to_bits()
				)?;
			}
		}
	}
	Ok(())
}

#[gtest]
fn refusing_a_deep_ragged_input_keeps_the_source_error_and_releases_siblings() -> Result<()> {
	let verified = source("input array[int,3] a; qubit q; x q;")?;
	let run = verified.runnable().or_fail()?;
	// A caller can construct a value that has more branching axes than
	// any valid rectangular array. Every level has siblings on both sides.
	let ragged = |leaf| -> Result<ClassicalValue> {
		let mut value = int(leaf)?;
		for _ in 0..RANK {
			value = ClassicalValue::Array(vec![int(1)?, value, int(2)?]);
		}
		Ok(value)
	};
	let mut inputs = RunInputs::default();
	inputs.insert("a", ragged(3)?)?;
	let copy = inputs.clone();
	verify_eq!(copy.get("a"), inputs.get("a"))?;
	verify_ne!(copy.get("a"), Some(&ragged(4)?))?;
	let mut backend = Observer::default();
	let refused = direct::run(run, &mut backend, &copy, InterpreterLimits::default())
		.err()
		.or_fail()?;
	verify_true!(matches!(refused.cause, RuntimeCause::InputType(name) if name == "a"))?;
	verify_eq!(refused.span.or_fail()?.range().start, 0)?;
	verify_eq!(backend.gates, 0)?;
	let released = allocation_counter::measure(|| drop((inputs, copy)));
	verify_eq!(released.count_total, 0)
}
