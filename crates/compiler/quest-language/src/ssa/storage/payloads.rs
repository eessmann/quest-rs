//! Numerical storage has two identity domains. A channel clone shares its
//! completeness check. Distinct channels may still share matrix allocations.
//! Ordinals are assigned in encounter order and scoped to the whole stream.
use super::{
	Error, Reader, Result, Writer,
	io::{Output, bytes},
};
use crate::{
	KrausChannel, MatrixPolicy, NumericalOperator, QuantumPayload,
	matrix::{self, MatrixStorage},
	semantic::retained::sum,
};
use num_complex::Complex64;
use std::collections::BTreeMap;

#[derive(Default)]
pub(super) struct Ordinals {
	matrices: BTreeMap<MatrixStorage, usize>,
	// The writer borrows each verified program for its entire lifetime.
	// The nonempty operator slice therefore cannot be recycled.
	channels: BTreeMap<*const NumericalOperator, usize>,
}

impl<'p, W: Output> Writer<'p, W> {
	pub(super) fn payload(&mut self, payload: &'p QuantumPayload) -> Result<()> {
		match payload {
			QuantumPayload::Matrix {
				matrix,
				control_states,
			} => {
				self.tag(0)?;
				self.operator(matrix)?;
				if self.first_allocation(control_states.as_ref())? {
					self.count(control_states.len())?;
					for &sign in control_states.iter() {
						self.tag(u8::from(sign))?;
					}
				}
			}
			QuantumPayload::Channel(channel) => {
				let key = channel.operators().as_ptr();
				if let Some(&index) = self.payloads.channels.get(&key) {
					self.tag(2)?;
					return self.index(index);
				}
				self.tag(1)?;
				self.word(channel.tolerance().to_bits())?;
				self.count(channel.operators().len())?;
				for op in channel.operators() {
					self.operator(op)?;
				}
				let ordinal = self.payloads.channels.len();
				self.budget
					.tree_entry::<*const NumericalOperator, usize>(ordinal)?;
				self.payloads.channels.insert(key, ordinal);
			}
		}
		Ok(())
	}

	pub(crate) fn operator(&mut self, op: &NumericalOperator) -> Result<()> {
		let key = op.storage();
		if let Some(&index) = self.payloads.matrices.get(&key) {
			self.tag(0)?;
			self.index(index)?;
		} else {
			let ordinal = self.payloads.matrices.len();
			self.budget.tree_entry::<MatrixStorage, usize>(ordinal)?;
			self.payloads.matrices.insert(key, ordinal);
			let dim = op.dimension();
			self.budget.work(cells(dim)?)?;
			self.tag(1)?;
			self.index(dim)?;
			let view = op.view();
			for row in 0..dim {
				for col in 0..dim {
					let value = view[(row, col)];
					self.word(value.re.to_bits())?;
					self.word(value.im.to_bits())?;
				}
			}
		}
		if let Some(evidence) = op.unitary_evidence() {
			self.tag(1)?;
			self.word(evidence.tolerance().to_bits())?;
			self.word(evidence.residual().to_bits())
		} else {
			self.tag(0)
		}
	}
}

pub(super) struct Pool {
	matrices: Vec<NumericalOperator>,
	channels: Vec<KrausChannel>,
	remaining: MatrixPolicy,
	verification_scratch: usize,
	work: usize,
}

impl Pool {
	pub const fn new(remaining: MatrixPolicy, work: usize) -> Self {
		Self {
			matrices: Vec::new(),
			channels: Vec::new(),
			remaining,
			verification_scratch: 0,
			work,
		}
	}

	fn debit(&mut self, dim: usize, count: usize) -> Result<usize> {
		let work = dim
			.checked_pow(3)
			.and_then(|n| n.checked_mul(16))
			.and_then(|n| n.checked_mul(count))
			.ok_or_else(|| Error::budget("stored matrix work overflow"))?;
		self.work = self
			.work
			.checked_sub(work)
			.ok_or_else(|| Error::budget("stored matrix work"))?;
		Ok(work)
	}

	// Independent verification checks each stored coherent instruction
	// once, after all banks have been read. Reserve its product against
	// the aggregate matrix policy without granting native evidence.
	pub(super) fn coherent_product(&mut self, matrix: &NumericalOperator) -> Result<()> {
		self.debit(matrix.dimension(), 1)?;
		self.verification_scratch = self.verification_scratch.max(matrix.bytes());
		self.check_peak()
	}
	fn check_peak(&self) -> Result<()> {
		if self.verification_scratch > self.remaining.max_bytes {
			return Err(Error::budget("stored coherent matrix scratch"));
		}
		Ok(())
	}
}

fn cells(dim: usize) -> Result<usize> {
	if !dim.is_power_of_two() {
		return Err(Error::invalid("invalid stored matrix dimension"));
	}
	dim.checked_mul(dim)
		.ok_or_else(|| Error::budget("stored matrix size"))
}

fn numerical(error: &matrix::Error) -> Error {
	match error {
		matrix::Error::Budget(reason) => Error::budget(reason),
		_ => Error::invalid(format!("invalid stored numerical data: {error}")),
	}
}

impl Reader<'_> {
	pub(super) fn payload(&mut self) -> Result<QuantumPayload> {
		match self.tag()? {
			0 => {
				let matrix = self.operator()?;
				let count = self.count(1)?;
				let signs = self.bytes(count)?;
				if signs.iter().any(|&bit| bit > 1) {
					return Err(Error::invalid("invalid stored control state"));
				}
				let scratch = bytes::<bool>(count)?;
				self.budget
					.reserve(sum([size_of::<[usize; 2]>(), scratch, scratch])?)?;
				let control_states = signs.iter().map(|&bit| bit == 1).collect::<Vec<_>>().into();
				self.budget.release(scratch);
				Ok(QuantumPayload::Matrix {
					matrix,
					control_states,
				})
			}
			1 => self.channel().map(QuantumPayload::Channel),
			2 => {
				let ordinal = self.index()?;
				self.payloads
					.channels
					.get(ordinal)
					.cloned()
					.map(QuantumPayload::Channel)
					.ok_or_else(|| Error::invalid("unknown stored channel"))
			}
			_ => Err(Error::invalid("unknown quantum capture")),
		}
	}

	fn channel(&mut self) -> Result<KrausChannel> {
		let tolerance = f64::from_bits(self.word()?);
		let count = self.count(10)?;
		if !tolerance.is_finite() || tolerance < 0.0 || count == 0 {
			return Err(Error::invalid("invalid stored channel"));
		}
		let scratch = bytes::<NumericalOperator>(count)?;
		self.budget.reserve(scratch)?;
		let mut operators = Vec::new();
		operators
			.try_reserve_exact(count)
			.map_err(|_| Error::budget("stored channel"))?;
		for _ in 0..count {
			operators.push(self.operator()?);
		}
		let dim = operators
			.first()
			.ok_or_else(|| Error::invalid("empty channel"))?
			.dimension();
		if operators.iter().any(|op| op.dimension() != dim) {
			return Err(Error::invalid("mixed channel dimensions"));
		}
		self.budget.grow(&mut self.payloads.channels, 1)?;
		// The constructor releases its Gram scratch before converting the
		// operators to an Arc slice. Both peaks overlap the input vector.
		let retained = sum([size_of::<[usize; 2]>(), scratch])?;
		self.budget.check(retained)?;
		self.gram(dim, count)?;
		let channel =
			KrausChannel::from_admitted_inputs(operators, tolerance, self.payloads.remaining)
				.map_err(|e| numerical(&e))?;
		self.budget.release(scratch);
		self.budget.reserve(retained)?;
		self.payloads.channels.push(channel.clone());
		Ok(channel)
	}

	fn gram(&mut self, dim: usize, count: usize) -> Result<usize> {
		let padded = self
			.payloads
			.remaining
			.check(dim, 1)
			.map_err(|e| numerical(&e))?;
		self.budget.check(padded)?;
		self.payloads.debit(dim, count)
	}

	fn operator(&mut self) -> Result<NumericalOperator> {
		let plain = match self.tag()? {
			0 => {
				let ordinal = self.index()?;
				self.payloads
					.matrices
					.get(ordinal)
					.cloned()
					.ok_or_else(|| Error::invalid("unknown stored matrix"))
			}
			1 => self.matrix(),
			_ => Err(Error::invalid("unknown stored operator")),
		}?;
		// Only the plain allocation is pooled. Never copy admission from a
		// previous use, a coherent routine's evidence or the channel check.
		match self.tag()? {
			0 => Ok(plain),
			1 => {
				let tolerance = f64::from_bits(self.word()?);
				let residual = self.word()?;
				let work = self.gram(plain.dimension(), 1)?;
				// admit_unitary counts the input as well as the Gram buffer.
				let policy = MatrixPolicy {
					max_bytes: sum([plain.bytes(), plain.bytes()])?,
				};
				let checked = plain
					.admit_unitary(tolerance, policy, work)
					.map_err(|e| numerical(&e))?;
				if checked
					.unitary_evidence()
					.is_none_or(|e| e.residual().to_bits() != residual)
				{
					return Err(Error::invalid("incorrect operator residual"));
				}
				Ok(checked)
			}
			_ => Err(Error::invalid("unknown operator evidence")),
		}
	}

	#[expect(
		clippy::arithmetic_side_effects,
		clippy::indexing_slicing,
		reason = "The checked input has exactly two words per matrix cell and from_fn supplies in-bounds coordinates"
	)]
	fn matrix(&mut self) -> Result<NumericalOperator> {
		let dim = self.index()?;
		let entries = cells(dim)?;
		self.budget.work(entries)?;
		let policy = self.payloads.remaining;
		let padded = policy.check(dim, 1).map_err(|e| numerical(&e))?;
		let input = self.bytes(bytes::<[u64; 2]>(entries)?)?;
		let (words, _) = input.as_chunks::<8>();
		if words
			.iter()
			.any(|word| !f64::from_le_bytes(*word).is_finite())
		{
			return Err(Error::invalid("nonfinite matrix entry"));
		}
		self.budget.grow(&mut self.payloads.matrices, 1)?;
		self.budget.reserve(sum([
			padded,
			size_of::<faer::Mat<Complex64>>(),
			size_of::<[usize; 2]>(),
		])?)?;
		self.payloads.remaining.max_bytes = policy
			.max_bytes
			.checked_sub(padded)
			.ok_or_else(|| Error::budget("stored matrix bytes"))?;
		self.payloads.check_peak()?;
		// Fill the admitted compact allocation directly from the borrowed
		// row-major bytes. There is no second matrix-sized staging buffer.
		let op = NumericalOperator::from_fn(dim, policy, |row, col| {
			let at = 2 * (row * dim + col);
			Complex64::new(
				f64::from_le_bytes(words[at]),
				f64::from_le_bytes(words[at + 1]),
			)
		})
		.map_err(|e| numerical(&e))?;
		self.payloads.matrices.push(op.clone());
		Ok(op)
	}
}
