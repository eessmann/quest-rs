//! Behavioral checks at the direct and prepared execution boundaries.
use super::{
	ClassicalValue, CompileLimits, GateRequest, InterpreterLimits, Observer, QuantumBackend,
	RunInputs, RuntimeCause, ScalarValue, VerifiedRoutineProgram, direct, int, io, semantic,
	source,
};
use crate::ssa::{InstructionKind, RepeatCount, Repetition};
use googletest::prelude::*;
use std::fmt::Write as _;

fn repeated(count: usize) -> Result<VerifiedRoutineProgram> {
	let checked = source(
		"def bump(qubit[2] q, mutable array[int,2] row, int amount) -> int {
            int delta = amount;
            row[0] += delta;
            x q;
            return row[0];
        }
        input int i;
        qubit[2] q;
        array[int,2,2] values = {{1,9},{4,6}};
        output int last = bump(q,values[i],2);
        output int after = values[0,0];",
	)?;
	let mut program = checked.program().clone();
	let modifiers = program
		.blocks
		.iter_mut()
		.filter(|block| block.region == program.entry)
		.flat_map(|block| &mut block.instructions)
		.find_map(|item| match &mut item.kind {
			InstructionKind::Call { modifiers, .. } => Some(modifiers),
			_ => None,
		})
		.or_fail()?;
	modifiers.repeat = Repetition::Fixed(RepeatCount::ONE.checked_mul(count)?);
	Ok(program.verify_with_captures(checked.captures().clone(), CompileLimits::default())?)
}

#[gtest]
fn repeated_references_reuse_the_workspace() -> Result<()> {
	let measure = |count| -> Result<_> {
		let program = repeated(count)?;
		let run = program.runnable().or_fail()?;
		let bytes = direct::runtime_storage(run, 2).or_fail()?;
		let limits = InterpreterLimits {
			call_frames: 2,
			storage_bytes: bytes,
			steps: usize::MAX,
		};
		let dispatch = direct::prepared::prepare_dispatch(run, InterpreterLimits::default())?;
		let mut results = Vec::new();
		for (prepared, i) in [(false, 0), (true, -1)] {
			let mut inputs = RunInputs::default();
			inputs.insert("i", int(i)?)?;
			let mut backend = Observer::default();
			let mut result = None;
			let allocation = allocation_counter::measure(|| {
				result = Some(if prepared {
					direct::run_prepared(run, &dispatch, &mut backend, &inputs, limits)
				} else {
					direct::run(run, &mut backend, &inputs, limits)
				});
			});
			let output = result.or_fail()??;
			let gates = count.checked_mul(2).or_fail()?;
			let last = i128::try_from(gates)?
				.checked_add(if i == 0 { 1 } else { 4 })
				.or_fail()?;
			verify_eq!(backend.gates, gates)?;
			// The entry contributes 21 steps. Each invocation adds entry,
			// block, body, both broadcast lanes and the return terminator.
			verify_eq!(
				output.steps,
				count
					.checked_mul(13)
					.and_then(|n| n.checked_add(21))
					.or_fail()?
			)?;
			verify_eq!(output.outputs.get("last"), Some(&int(last)?))?;
			verify_eq!(
				output.outputs.get("after"),
				Some(&int(if i == 0 { last } else { 1 })?)
			)?;
			verify_le!(usize::try_from(allocation.bytes_max)?, bytes)?;
			eprintln!(
				"count {count} prepared {prepared}, bytes {bytes}, steps {}, {allocation:?}",
				output.steps
			);
			results.push((
				allocation.count_total,
				allocation.bytes_total,
				allocation.bytes_max,
			));
		}
		Ok((bytes, results))
	};
	let one = measure(1)?;
	let many = measure(32_768)?;
	verify_eq!(one, many)
}

#[gtest]
fn repeated_calls_refuse_at_the_boundary_and_retry_on_the_same_dispatch() -> Result<()> {
	let program = repeated(3)?;
	let run = program.runnable().or_fail()?;
	let dispatch = direct::prepared::prepare_dispatch(run, InterpreterLimits::default())?;
	let mut inputs = RunInputs::default();
	inputs.insert("i", int(0)?)?;
	let bytes = direct::runtime_storage(run, 2).or_fail()?;
	let limits = InterpreterLimits {
		call_frames: 2,
		storage_bytes: bytes,
		steps: 60,
	};
	for prepared in [false, true] {
		let execute = |backend: &mut Observer, limits| {
			if prepared {
				direct::run_prepared(run, &dispatch, backend, &inputs, limits)
			} else {
				direct::run(run, backend, &inputs, limits)
			}
		};
		let mut backend = Observer::default();
		let short = InterpreterLimits {
			storage_bytes: bytes.checked_sub(1).or_fail()?,
			..limits
		};
		let refused = execute(&mut backend, short).err().or_fail()?;
		verify_true!(matches!(refused.cause, RuntimeCause::StorageLimit))?;
		let short = InterpreterLimits {
			call_frames: 1,
			..limits
		};
		let refused = execute(&mut backend, short).err().or_fail()?;
		verify_true!(matches!(refused.cause, RuntimeCause::FrameLimit))?;
		verify_eq!(refused.context.len(), 1)?;
		verify_eq!(backend.gates, 0)?;
		for steps in 0..limits.steps {
			let mut observer = Observer::default();
			let error = execute(&mut observer, InterpreterLimits { steps, ..limits })
				.err()
				.or_fail()?;
			verify_true!(matches!(error.cause, RuntimeCause::StepLimit))?;
			// Each two-lane broadcast is debited before its first effect.
			let expected = match steps {
				0..=24 => 0,
				25..=37 => 2,
				38..=50 => 4,
				_ => 6,
			};
			verify_eq!(observer.gates, expected)?;
		}
		let output = execute(&mut backend, limits)?;
		verify_eq!(output.steps, 60)?;
		verify_eq!(backend.gates, 6)?;
		verify_eq!(output.outputs.get("last"), Some(&int(7)?))?;
	}
	Ok(())
}

const LOOP: &str = "def sample(qubit[2] q, mutable array[bit[2],2] row, int k) {
    h q;
    bit[2] b = measure q;
    row[k] = b;
    row[k,0] = b[1];
    reset q;
}
def relay(qubit[2] q,mutable array[bit[2],2,2] data, int i, int k) {
    sample(q,data[i],k);
}
input int n;
input int i;
qubit[2] q;
array[bit[2],2,2] data={{\"00\",\"00\"},{\"00\",\"00\"}};
int k=0;
while (k < n) {
    if (k % 2 == 0) { x q[0]; }
    relay(q,data,i,k % 2);
    k += 1;
}
output array[bit[2],2,2] after = data;";

#[gtest]
fn nested_bit_arrays_and_loop_visits_share_one_workspace() -> Result<()> {
	let program = source(LOOP)?;
	let run = program.runnable().or_fail()?;
	let limits = InterpreterLimits::default();
	let dispatch = direct::prepared::prepare_dispatch(run, limits)?;
	let mut expected = None;
	for n in [1, 2, 257] {
		let mut inputs = RunInputs::default();
		inputs.insert("i", int(-1)?)?;
		inputs.insert("n", int(n)?)?;
		for prepared in [false, true] {
			let mut observer = Observer::default();
			let mut result = None;
			let allocation = allocation_counter::measure(|| {
				result = Some(if prepared {
					direct::run_prepared(run, &dispatch, &mut observer, &inputs, limits)
				} else {
					direct::run(run, &mut observer, &inputs, limits)
				});
			});
			let output = result.or_fail()??;
			let measured = usize::try_from(n)?.checked_mul(2).or_fail()?;
			verify_eq!(output.completed_measurements, measured)?;
			verify_eq!(output.completed_resets, measured)?;
			let bit = ClassicalValue::Scalar(ScalarValue::bitstring("00")?);
			let row = ClassicalValue::Array(vec![bit; 2]);
			verify_eq!(
				output.outputs.get("after"),
				Some(&ClassicalValue::Array(vec![row; 2]))
			)?;
			let footprint = (
				allocation.bytes_max,
				allocation.count_total,
				allocation.bytes_total,
			);
			verify_eq!(*expected.get_or_insert(footprint), footprint)?;
		}
	}
	Ok(())
}

#[gtest]
fn changed_inputs_match_seeded_execution_through_loop_branches_and_refusals() -> Result<()> {
	use super::super::{Vector, compare};
	use crate::vm::reference;
	use proptest::test_runner::{Config, RngAlgorithm, TestCaseError, TestRng, TestRunner};
	let module = super::super::super::import("repeated sample", LOOP)?.into_typed();
	let checked = semantic::linked(module.syntax(), CompileLimits::default())?;
	let original = reference::comparison(module)?;
	let run = checked.runnable().or_fail()?;
	let dispatch = direct::prepared::prepare_dispatch(run, InterpreterLimits::default())?;
	let mut runner = TestRunner::new_with_rng(
		Config {
			failure_persistence: None,
			..Config::default()
		},
		TestRng::deterministic_rng(RngAlgorithm::ChaCha),
	);
	verify_gt!(runner.config().cases, 0)?;
	runner
		.run(
			&(0_i128..=5, -2_i128..=2, 0_u64..=8, 1_usize..=350),
			|(n, i, seed, steps)| {
				let case = || -> Result<()> {
					let mut inputs = RunInputs::default();
					inputs.insert("n", int(n)?)?;
					inputs.insert("i", int(i)?)?;
					let limits = InterpreterLimits {
						steps,
						..InterpreterLimits::default()
					};
					for start in 0..4 {
						let mut expected = Vector::new(2, start, seed);
						let source =
							reference::run(&original.draft, &mut expected, &inputs, &[], limits);
						let mut plain = Vector::new(2, start, seed);
						let output = direct::run(run, &mut plain, &inputs, limits);
						compare((&source, &expected), (&output, &plain))?;
						let mut prepared = Vector::new(2, start, seed);
						let output =
							direct::run_prepared(run, &dispatch, &mut prepared, &inputs, limits);
						compare((&source, &expected), (&output, &prepared))?;
					}
					Ok(())
				};
				case().map_err(|error| TestCaseError::fail(error.to_string()))
			},
		)
		.map_err(|error| io::Error::other(error.to_string()))?;
	Ok(())
}

#[gtest]
fn a_single_lane_reuses_root_controls_across_signed_nested_calls() -> Result<()> {
	use super::super::{Vector, compare};
	use crate::vm::reference;
	let text = "gate turn a,b { ctrl @ x a,b; s a; }
        gate pair a,b { turn b,a; h b; }
        input int n;
        qubit[3] q;
        negctrl @ pow(n) @ pair q[0],q[2],q[1];";
	let module = super::super::super::import("controlled pair", text)?.into_typed();
	let checked = semantic::linked(module.syntax(), CompileLimits::default())?;
	let original = reference::comparison(module)?;
	let run = checked.runnable().or_fail()?;
	let limits = InterpreterLimits::default();
	let dispatch = direct::prepared::prepare_dispatch(run, limits)?;
	for n in [-3, 0, 2] {
		let mut inputs = RunInputs::default();
		inputs.insert("n", int(n)?)?;
		for start in 0..8 {
			let mut expected = Vector::new(3, start, 17);
			let source = reference::run(&original.draft, &mut expected, &inputs, &[], limits);
			verify_true!(source.is_ok())?;
			let mut plain = Vector::new(3, start, 17);
			let output = direct::run(run, &mut plain, &inputs, limits);
			compare((&source, &expected), (&output, &plain))?;
			let mut prepared = Vector::new(3, start, 17);
			let output = direct::run_prepared(run, &dispatch, &mut prepared, &inputs, limits);
			compare((&source, &expected), (&output, &prepared))?;
		}
	}
	Ok(())
}

#[gtest]
fn a_failed_assertion_can_use_the_entire_scratch_allowance() -> Result<()> {
	// An explicit barrier and a diagnostic both fit, but the diagnostic
	// must not be cloned while the barrier allocation is still live.
	let original =
		source("input int stride; qubit[4096] q; for int i in [0:stride:0] { barrier q; }")?;
	let mut table = original.program().clone();
	let message = table
		.blocks
		.iter_mut()
		.flat_map(|b| &mut b.instructions)
		.find_map(|item| match &mut item.kind {
			InstructionKind::Assert { message, .. } => Some(message),
			_ => None,
		})
		.or_fail()?;
	*message = "x".repeat(32_768);
	let checked =
		table.verify_with_captures(original.captures().clone(), CompileLimits::default())?;
	let run = checked.runnable().or_fail()?;
	let dispatch = direct::prepared::prepare_dispatch(run, InterpreterLimits::default())?;
	let mut inputs = RunInputs::default();
	inputs.insert("stride", int(0)?)?;
	let limits = InterpreterLimits {
		call_frames: 1,
		storage_bytes: direct::runtime_storage(run, 1).or_fail()?,
		..InterpreterLimits::default()
	};
	for prepared in [false, true] {
		let mut result = None;
		let mut backend = Observer::default();
		let allocation = allocation_counter::measure(|| {
			result = Some(if prepared {
				direct::run_prepared(run, &dispatch, &mut backend, &inputs, limits)
			} else {
				direct::run(run, &mut backend, &inputs, limits)
			});
		});
		let error = result.or_fail()?.err().or_fail()?;
		verify_true!(
			matches!(&error.cause,RuntimeCause::Assertion(message) if message.len()==32_768)
		)?;
		eprintln!("rollback budget {} {allocation:?}", limits.storage_bytes);
		verify_le!(usize::try_from(allocation.bytes_max)?, limits.storage_bytes)?;
	}
	Ok(())
}

#[derive(Default)]
struct Wide {
	gates: usize,
	barriers: usize,
}

impl QuantumBackend for Wide {
	type Error = io::Error;

	fn apply_gate(&mut self, request: GateRequest<'_>) -> io::Result<()> {
		if request.targets != [128]
			|| request.controls.len() != 128
			|| request
				.controls
				.iter()
				.enumerate()
				.any(|(index, c)| !c.positive || c.qubit != index)
		{
			return Err(io::Error::other("control prefix changed"));
		}
		self.gates = self.gates.saturating_add(1);
		Ok(())
	}
	fn barrier(&mut self, wires: &[usize]) -> io::Result<()> {
		if !wires.iter().copied().eq(0..4096) {
			return Err(io::Error::other("barrier order changed"));
		}
		self.barriers = self.barriers.saturating_add(1);
		Ok(())
	}
	fn measure(&mut self, _: usize) -> io::Result<bool> {
		Err(io::Error::other("unexpected measurement"))
	}
	fn reset(&mut self, _: usize) -> io::Result<()> {
		Err(io::Error::other("unexpected reset"))
	}
}

#[gtest]
fn a_large_control_prefix_and_explicit_barrier_keep_the_original_allowance() -> Result<()> {
	let mut wires = String::new();
	for i in 0..128 {
		write!(wires, "q[{i}],")?;
	}
	let text = format!("qubit[4096] q; ctrl(128) @ x {wires}q[128]; barrier q;");
	let original = source(&text)?;
	let mut table = original.program().clone();
	// Take stores static indices. Removing the unused index constants
	// exposes the tight budget without any extra classical headroom.
	for block in &mut table.blocks {
		block
			.instructions
			.retain(|item| !matches!(item.kind, InstructionKind::Constant(_)));
	}
	let checked =
		table.verify_with_captures(original.captures().clone(), CompileLimits::default())?;
	let entry = checked.runnable().or_fail()?;
	let dispatch = direct::prepared::prepare_dispatch(entry, InterpreterLimits::default())?;
	let bytes = direct::runtime_storage(entry, 1).or_fail()?;
	#[cfg(target_pointer_width = "64")]
	verify_eq!(bytes, 40_295)?;
	let inputs = RunInputs::default();
	let limits = InterpreterLimits {
		storage_bytes: bytes,
		call_frames: 1,
		..InterpreterLimits::default()
	};
	for prepared in [false, true] {
		let mut backend = Wide::default();
		let mut result = None;
		let allocation = allocation_counter::measure(|| {
			result = Some(if prepared {
				direct::run_prepared(entry, &dispatch, &mut backend, &inputs, limits)
			} else {
				direct::run(entry, &mut backend, &inputs, limits)
			});
		});
		result.or_fail()??;
		verify_eq!((backend.gates, backend.barriers), (1, 1))?;
		eprintln!("overlapping buffers, budget {bytes}, {allocation:?}");
		verify_le!(usize::try_from(allocation.bytes_max)?, bytes)?;
	}
	Ok(())
}
