//! Conservative owned result storage, shared by batches and collective admission.
use crate::{Error, Result};
use quest_compile::language::ssa::VerifiedProgram;
#[cfg(any(test, all(feature = "mpi", quest_native_mpi)))]
use quest_compile::language::vm::{ClassicalValue, RunOutput};

pub fn estimated_bytes(program: &VerifiedProgram) -> Result<usize> {
	quest_compile::language::vm::output_storage(program).ok_or(Error::Overflow)
}

/// Versioned, deterministic result contract; includes exact scalar bits and widths.
#[cfg(any(test, all(feature = "mpi", quest_native_mpi)))]
pub fn encode(output: &RunOutput, limit: usize) -> Result<Vec<u8>> {
	let mut bytes = Vec::new();
	stream(output, limit, |chunk| {
		bytes
			.try_reserve_exact(chunk.len())
			.map_err(|_| Error::Allocation)?;
		bytes.extend_from_slice(chunk);
		Ok(())
	})?;
	Ok(bytes)
}

/// Borrow a frozen result in v2 order. Charge every emitted byte, including
/// each array header, against one allowance before calling the sink.
#[cfg(any(test, all(feature = "mpi", quest_native_mpi)))]
pub fn stream(
	output: &RunOutput,
	limit: usize,
	sink: impl FnMut(&[u8]) -> Result<()>,
) -> Result<usize> {
	let mut encoder = Encoder {
		sink,
		written: 0,
		limit,
	};
	encoder.word(2)?;
	for value in [
		output.completed_measurements,
		output.completed_resets,
		output.allocated_qubits,
		output.steps,
		output.outputs.len(),
	] {
		encoder.word(u64::try_from(value).map_err(|_| Error::Overflow)?)?;
	}
	for (name, value) in &output.outputs {
		encoder.word(u64::try_from(name.len()).map_err(|_| Error::Overflow)?)?;
		encoder.append(name.as_bytes())?;
		encoder.value(value)?;
	}
	Ok(encoder.written)
}
#[cfg(any(test, all(feature = "mpi", quest_native_mpi)))]
struct Encoder<F> {
	sink: F,
	written: usize,
	limit: usize,
}
#[cfg(any(test, all(feature = "mpi", quest_native_mpi)))]
impl<F: FnMut(&[u8]) -> Result<()>> Encoder<F> {
	fn append(&mut self, bytes: &[u8]) -> Result<()> {
		let requested = self
			.written
			.checked_add(bytes.len())
			.ok_or(Error::Overflow)?;
		if requested > self.limit {
			return Err(Error::Budget {
				requested,
				available: self.limit,
			});
		}
		(self.sink)(bytes)?;
		self.written = requested;
		Ok(())
	}
	fn word(&mut self, value: u64) -> Result<()> {
		self.append(&value.to_le_bytes())
	}
	fn value(&mut self, value: &ClassicalValue) -> Result<()> {
		// Only nonempty sibling suffixes need to be resumed. Each such
		// axis at least doubles the verified array's usize element count.
		// Match the VM's fixed inline traversal without allocating.
		let mut pending = [None; size_of::<usize>().saturating_mul(8)];
		let mut depth = 0usize;
		let mut row = std::slice::from_ref(value);
		loop {
			let Some((head, tail)) = row.split_first() else {
				let Some(parent) = depth.checked_sub(1) else {
					return Ok(());
				};
				depth = parent;
				row = pending
					.get_mut(depth)
					.and_then(Option::take)
					.ok_or(Error::Overflow)?;
				continue;
			};
			row = tail;
			match head {
				ClassicalValue::Array(values) => {
					self.word(0)?;
					self.word(u64::try_from(values.len()).map_err(|_| Error::Overflow)?)?;
					if !tail.is_empty() {
						*pending.get_mut(depth).ok_or(Error::Overflow)? = Some(tail);
						depth = depth.checked_add(1).ok_or(Error::Overflow)?;
					}
					row = values;
				}
				ClassicalValue::Scalar(value) => {
					for word in scalar_words(*value)? {
						self.word(word)?;
					}
				}
			}
		}
	}
}

// The same v2 scalar representation binds procedure values and outputs.
#[cfg(any(test, all(feature = "mpi", quest_native_mpi)))]
pub fn scalar_words(value: quest_compile::language::classical::ScalarValue) -> Result<[u64; 3]> {
	use quest_compile::language::classical::{FloatWidth, ScalarType};
	let (tag, width) = match value.ty() {
		ScalarType::Bool => (1, 1),
		ScalarType::Bit(w) => (2, u64::from(w.value())),
		ScalarType::Int(w) => (3, u64::from(w.value())),
		ScalarType::Uint(w) => (4, u64::from(w.value())),
		ScalarType::Angle(w) => (5, u64::from(w.value())),
		ScalarType::Float(FloatWidth::F32) => (6, 32),
		ScalarType::Float(FloatWidth::F64) => (6, 64),
	};

	let bits = match value.ty() {
		ScalarType::Bool => value.to_bool().map(u64::from),
		ScalarType::Float(_) => value.to_f64().map(f64::to_bits),
		_ => value.raw_bits(),
	}
	.map_err(|_| Error::Value("invalid collective scalar"))?;

	Ok([tag, width, bits])
}

#[cfg(test)]
mod tests {
	use super::{ClassicalValue, RunOutput, encode, estimated_bytes};
	use googletest::prelude::*;
	use quest_compile::language::classical::ScalarValue;

	#[gtest]
	fn stream_preserves_v2_branching_lengths_and_exact_bits() -> Result<()> {
		use quest_compile::language::classical::FloatWidth;
		let mut rows = Vec::new();
		for values in [[2., -0., -5.], [0., -0., 9.]] {
			let mut cells = Vec::new();
			for value in values {
				cells.push(ClassicalValue::Scalar(ScalarValue::floating(
					FloatWidth::F64,
					value,
				)?));
			}
			rows.push(ClassicalValue::Array(vec![ClassicalValue::Array(cells)]));
		}
		let output = RunOutput {
			outputs: [
				("rows".into(), ClassicalValue::Array(rows)),
				(
					"mask".into(),
					ClassicalValue::Scalar(ScalarValue::bitstring("01001")?),
				),
			]
			.into(),
			completed_measurements: 3,
			completed_resets: 2,
			allocated_qubits: 4,
			steps: 17,
		};
		// A worked v2 record, in name order. The middle dimension is a singleton.
		let words = |values: &[u64]| {
			values
				.iter()
				.flat_map(|v| v.to_le_bytes())
				.collect::<Vec<_>>()
		};
		let mut expected = words(&[2, 3, 2, 4, 17, 2, 4]);
		expected.extend(b"mask");
		expected.extend(words(&[2, 5, 9, 4]));
		expected.extend(b"rows");
		expected.extend(words(&[
			0,
			2,
			0,
			1,
			0,
			3,
			6,
			64,
			2f64.to_bits(),
			6,
			64,
			1 << 63,
			6,
			64,
			(-5f64).to_bits(),
			0,
			1,
			0,
			3,
			6,
			64,
			0,
			6,
			64,
			1 << 63,
			6,
			64,
			9f64.to_bits(),
		]));
		let limit = expected.len();
		let mut remaining = expected.as_slice();
		let length = super::stream(&output, limit, |chunk| {
			remaining = remaining
				.strip_prefix(chunk)
				.ok_or(crate::Error::Value("unexpected v2 output"))?;
			Ok(())
		})?;
		verify_true!(remaining.is_empty())?;
		verify_eq!(length, limit)?;
		verify_eq!(encode(&output, limit)?, expected)
	}

	#[gtest]
	fn collective_output_encoding_binds_values_and_execution_counts() -> Result<()> {
		let first = RunOutput {
			outputs: [(
				"result".into(),
				ClassicalValue::Scalar(ScalarValue::boolean(false)),
			)]
			.into(),
			completed_measurements: 1,
			completed_resets: 0,
			allocated_qubits: 1,
			steps: 8,
		};
		let encoded = encode(&first, 4096)?;
		let mut other = first.clone();
		other.completed_measurements = 0;
		expect_ne!(encoded, encode(&other, 4096)?);
		other = first.clone();
		other.completed_resets = 1;
		expect_ne!(encoded, encode(&other, 4096)?);
		other = first.clone();
		other.steps = 9;
		expect_ne!(encoded, encode(&other, 4096)?);
		other = first.clone();
		other.outputs.insert(
			"result".into(),
			ClassicalValue::Scalar(ScalarValue::boolean(true)),
		);
		expect_ne!(encoded, encode(&other, 4096)?);
		expect_true!(matches!(
			encode(&first, 1),
			Err(crate::Error::Budget { .. })
		));
		Ok(())
	}
	#[test]
	fn scalar_output_admission_includes_names_and_map_cells() {
		let program = quest_compile::Program::parse("output int answer=42;", "outputs")
			.unwrap()
			.verify()
			.unwrap()
			.compile()
			.unwrap();
		assert!(
			estimated_bytes(program.ssa()).unwrap()
				> program.resources().classical_bytes + size_of::<RunOutput>()
		);
	}
}
