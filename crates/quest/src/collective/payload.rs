//! Full semantic values and canonical cache-sharing graph, streamed into a step's common
//! input; addresses are never serialized.
use crate::{
	Error, Result,
	collective::{CommonInput, Step},
};
use quest_compile::{
	BoundGate, Control, ControlState, Operation, OracleFragment, QubitId, RegionPlan,
};

/// Make a fallible encoding a common input of `step`. A single process never encodes it.
pub fn require_equal<S: ?Sized>(
	step: &mut Step<'_, S>,
	encode: impl FnOnce(&mut CommonInput<'_>) -> Result<()>,
) -> Result<()> {
	let mut outcome = Ok(());
	step.require_equal_with(|sink| outcome = encode(sink));
	outcome
}
/// Stream `plan`. The encoding delimits itself, and `limit` bounds the tables that
/// number its shared matrices and oracle bodies.
pub fn encode(plan: &RegionPlan, limit: usize, sink: &mut CommonInput<'_>) -> Result<()> {
	let mut out = Encoder {
		sink,
		limit,
		scratch_bytes: 0,
		matrices: Vec::new(),
		oracles: Vec::new(),
	};
	out.word(3); // Versioned canonical execution payload with numerical evidence.
	out.word(plan.num_qubits());
	out.word(plan.num_bits());
	out.word(plan.instructions().len());
	for instruction in plan.instructions() {
		out.operation(instruction.operation(), 0)?;
	}
	Ok(())
}
struct Encoder<'a, 's, 'd> {
	sink: &'s mut CommonInput<'d>,
	limit: usize,
	scratch_bytes: usize,
	matrices: Vec<usize>,
	oracles: Vec<&'a OracleFragment>,
}
impl<'a> Encoder<'a, '_, '_> {
	/// Charge one more table entry of `additional` bytes.
	fn admit_entry(&mut self, additional: usize) -> Result<()> {
		let requested = self
			.scratch_bytes
			.checked_add(additional)
			.ok_or(Error::Overflow)?;
		if requested > self.limit {
			return Err(Error::Budget {
				requested,
				available: self.limit,
			});
		}
		self.scratch_bytes = requested;
		Ok(())
	}
	fn matrix_identity(&mut self, address: usize) -> Result<()> {
		let index = if let Some(index) = self.matrices.iter().position(|&seen| seen == address) {
			index
		} else {
			self.admit_entry(size_of::<usize>())?;
			self.matrices
				.try_reserve_exact(1)
				.map_err(|_| Error::Allocation)?;
			let index = self.matrices.len();
			self.matrices.push(address);
			index
		};
		// Only the deterministic first-occurrence index crosses ranks. Every
		// matrix's full numerical content is still encoded independently.
		self.word(index);
		Ok(())
	}
	fn oracle_identity(&mut self, fragment: &'a OracleFragment) -> Result<()> {
		let index = if let Some(index) = self
			.oracles
			.iter()
			.position(|seen| seen.shares_storage_with(fragment))
		{
			index
		} else {
			self.admit_entry(size_of::<&OracleFragment>())?;
			self.oracles
				.try_reserve_exact(1)
				.map_err(|_| Error::Allocation)?;
			let index = self.oracles.len();
			self.oracles.push(fragment);
			index
		};
		self.word(index);
		Ok(())
	}
	fn raw(&mut self, value: &[u8]) {
		self.sink.write_bytes(value);
	}
	fn word(&mut self, value: usize) {
		self.sink.write_word(value);
	}
	fn float(&mut self, value: f64) {
		self.sink.write_float(value);
	}
	fn targets(&mut self, values: &[QubitId]) {
		self.word(values.len());
		for value in values {
			self.word(value.index());
		}
	}
	fn controls(&mut self, values: &[Control]) {
		self.word(values.len());
		for value in values {
			self.word(value.qubit().index());
			self.word(usize::from(value.state() == ControlState::One));
		}
	}
	fn gate(&mut self, gate: &BoundGate) {
		let (tag, angles): (usize, &[f64]) = match gate {
			BoundGate::Id => (0, &[]),
			BoundGate::X => (1, &[]),
			BoundGate::Y => (2, &[]),
			BoundGate::Z => (3, &[]),
			BoundGate::H => (4, &[]),
			BoundGate::S => (5, &[]),
			BoundGate::Sdg => (6, &[]),
			BoundGate::T => (7, &[]),
			BoundGate::Tdg => (8, &[]),
			BoundGate::Sx => (9, &[]),
			BoundGate::Sxdg => (10, &[]),
			BoundGate::Swap => (11, &[]),
			BoundGate::Rx(a) => (12, std::slice::from_ref(a)),
			BoundGate::Ry(a) => (13, std::slice::from_ref(a)),
			BoundGate::Rz(a) => (14, std::slice::from_ref(a)),
			BoundGate::Phase(a) => (15, std::slice::from_ref(a)),
			BoundGate::U { theta, phi, lambda } => {
				self.word(16);
				self.float(*theta);
				self.float(*phi);
				self.float(*lambda);
				return;
			}
		};
		self.word(tag);
		for angle in angles {
			self.float(*angle);
		}
	}
	fn operation(&mut self, operation: &'a Operation, depth: usize) -> Result<()> {
		if depth > 256 {
			return Err(Error::Unsupported("collective oracle nesting beyond 256"));
		}
		match operation {
			Operation::Gate {
				gate,
				targets,
				controls,
			} => {
				self.word(0);
				self.gate(gate);
				self.targets(targets);
				self.controls(controls);
				Ok(())
			}
			Operation::GlobalPhase { radians, controls } => {
				self.word(1);
				self.float(*radians);
				self.controls(controls);
				Ok(())
			}
			Operation::Numerical {
				matrix,
				targets,
				controls,
			} => {
				self.word(2);
				self.matrix_identity(matrix.view().as_ptr().addr())?;
				self.targets(targets);
				self.controls(controls);
				for word in matrix.evidence_identity() {
					self.raw(&word.to_le_bytes());
				}
				self.word(matrix.dimension());
				let view = matrix.view();
				for row in 0..matrix.dimension() {
					for col in 0..matrix.dimension() {
						self.float(view[(row, col)].re);
						self.float(view[(row, col)].im);
					}
				}
				Ok(())
			}
			Operation::Oracle {
				fragment,
				targets,
				controls,
			} => {
				self.word(3);
				self.oracle_identity(fragment)?;
				self.targets(targets);
				self.controls(controls);
				self.word(fragment.num_qubits());
				self.word(usize::from(fragment.is_adjoint()));
				self.word(fragment.operations().len());
				for operation in fragment.operations() {
					self.operation(operation, depth.checked_add(1).ok_or(Error::Overflow)?)?;
				}
				Ok(())
			}
			Operation::Barrier { qubits } => {
				self.word(4);
				self.targets(qubits);
				Ok(())
			}
			Operation::Measure { .. }
			| Operation::Reset { .. }
			| Operation::Channel { .. }
			| Operation::Conditional { .. } => Err(Error::Unsupported(
				"collective preparation requires coherent operations",
			)),
		}
	}
}
