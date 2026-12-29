//! Address-independent common input of one closed coherent preparation.
use super::{
	AdmissionEvent, DeploymentSnapshot, Error, Pending, PreparationInputs, ProfileOperation, Result,
};
use quest_compile::{
	LanguageError,
	language::{
		diagnostic::ResourceKind,
		quantum::ControlState,
		routine::inspect::{Checked, Digest},
		semantic::{CompileLimits, SemanticError},
	},
};

#[derive(Clone, Copy)]
pub(crate) struct Limits {
	pub(crate) work: usize,
	pub(crate) output_bytes: usize,
}

pub(super) struct Common {
	digest: Digest,
	work: usize,
}

impl Common {
	pub(super) fn new(
		inputs: &PreparationInputs,
		deployment: DeploymentSnapshot,
		work: usize,
	) -> Result<Self> {
		let mut common = Self {
			digest: Digest::default(),
			work,
		};
		common.bytes(b"quest.coherent\x01")?;
		common.bytes(&inputs.fingerprint_bytes())?;
		// State vector only. Never agree on rank or available storage.
		common.index(deployment.width())?;
		common.index(deployment.nodes())?;
		common.bytes(&deployment.local_amplitudes().to_le_bytes())?;
		common.bytes(
			&[
				deployment.gpu(),
				deployment.multithreaded(),
				deployment.distributed(),
			]
			.map(u8::from),
		)?;
		Ok(common)
	}

	// Use the checked stream's unit of work, one per started 64-bit word.
	fn bytes(&mut self, bytes: &[u8]) -> Result<()> {
		self.debit(bytes.len().div_ceil(8))?;
		self.digest.update(bytes);
		Ok(())
	}

	fn debit(&mut self, words: usize) -> Result<()> {
		self.work = self.work.checked_sub(words).ok_or_else(|| {
			LanguageError::Semantic(SemanticError::limit(
				ResourceKind::CompileNodes,
				words,
				self.work,
				"coherent preparation agreement",
			))
		})?;
		Ok(())
	}

	fn index(&mut self, value: usize) -> Result<()> {
		self.bytes(
			&u64::try_from(value)
				.map_err(|_| Error::Overflow)?
				.to_le_bytes(),
		)
	}

	// Delimit the variable-length discovery stream with a distinct end
	// marker. Given each call's physical intervals and direction, the
	// checked roots fix all child remapping, select arms, inverse pairs,
	// edit projections and static powers. The VM supplies the evaluated
	// bits in check order, independent of local specialization.
	pub(super) fn observe(&mut self, event: AdmissionEvent<'_>) -> Result<()> {
		match event {
			AdmissionEvent::Profile(operation) => self.profile(operation),
			AdmissionEvent::GateAngle(value) => self.angle(3, value),
			AdmissionEvent::Phase(value) => self.angle(4, value),
			AdmissionEvent::Actual(value) => self.angle(5, value),
			AdmissionEvent::Procedure(count) => {
				self.bytes(&[6])?;
				self.index(count)
			}
			AdmissionEvent::ProcedureValue(values) => {
				self.bytes(&[13])?;
				self.index(values.len())?;
				for &value in values {
					for word in crate::output_storage::scalar_words(value)? {
						self.bytes(&word.to_le_bytes())?;
					}
				}
				Ok(())
			}
			AdmissionEvent::ProcedureReference { slot, start, len } => {
				self.bytes(&[14])?;
				self.index(slot)?;
				self.index(start)?;
				self.index(len)
			}
			AdmissionEvent::Call {
				count,
				adjoint,
				controls,
			} => {
				self.bytes(&[7, u8::from(adjoint)])?;
				self.index(count)?;
				self.signs(
					controls.len(),
					controls.iter().map(|&s| s == ControlState::One),
				)
			}
			AdmissionEvent::Operand { base, width } => {
				self.bytes(&[8])?;
				self.index(base)?;
				self.index(width)
			}
			AdmissionEvent::Builtin { count, request } => {
				self.bytes(&[9, u8::from(request.inverse)])?;
				self.index(count)?;
				let name = request.gate.definition().name.as_bytes();
				self.index(name.len())?;
				self.bytes(name)?;
				self.index(request.parameters.len())?;
				for &value in request.parameters {
					self.bytes(&value.to_bits().to_le_bytes())?;
				}
				self.index(request.controls.len())?;
				for control in request.controls {
					self.index(control.qubit)?;
					self.bytes(&[u8::from(control.positive)])?;
				}
				self.operands(request.targets)
			}
			AdmissionEvent::ZeroBuiltin => self.bytes(&[10]),
			AdmissionEvent::Payload(wires) => {
				self.bytes(&[11])?;
				self.operands(wires)
			}
			AdmissionEvent::Barrier(wires) => {
				self.bytes(&[12])?;
				self.operands(wires)
			}
		}
	}

	fn operands(&mut self, wires: &[usize]) -> Result<()> {
		self.index(wires.len())?;
		for &wire in wires {
			self.index(wire)?;
		}
		Ok(())
	}

	fn angle(&mut self, kind: u8, value: f64) -> Result<()> {
		self.bytes(&[kind])?;
		self.bytes(&value.to_bits().to_le_bytes())
	}

	fn profile(&mut self, operation: ProfileOperation<'_>) -> Result<()> {
		let signs = match operation {
			ProfileOperation::Gate(kind, signs) => {
				self.bytes(&[1])?;
				let name = kind.definition().name.as_bytes();
				self.index(name.len())?;
				self.bytes(name)?;
				signs
			}
			ProfileOperation::Matrix(matrix, signs) => {
				self.bytes(&[2])?;
				self.index(matrix.dimension())?;
				signs
			}
		};
		self.signs(signs.count(), signs.values())
	}

	fn signs(&mut self, count: usize, values: impl Iterator<Item = bool>) -> Result<()> {
		self.index(count)?;
		for sign in values {
			self.bytes(&[u8::from(sign)])?;
		}
		Ok(())
	}

	pub(super) fn finish(
		mut self,
		pending: &Pending<'_>,
		output_bytes: usize,
		storage_bytes: usize,
	) -> Result<([u8; 32], usize)> {
		self.bytes(&[0])?;
		let closed = &pending.plan.dispatch;
		// Counting the active subset visits all the publication's rows.
		self.debit(
			pending
				.plan
				.operations
				.dispatch()
				.prepared_routine_profiles(),
		)?;
		let profiles = closed.prepared_routine_profiles();
		self.index(profiles)?;
		let source = pending.source();
		// The live owner and all uploads have reservations at this point.
		// Give every physical operand the same allocation namespace as
		// both checked editions, including inactive and unused captures.
		let roots = [
			Checked::original(source.original()),
			Checked::program(source.verified()),
		]
		.into_iter()
		.chain(
			closed
				.matrices()
				.map(|(_, matrix, _)| Checked::matrix(matrix)),
		);
		let (_, left) = self
			.digest
			.checked(
				roots,
				CompileLimits {
					nodes: self.work,
					storage_bytes,
					..CompileLimits::default()
				},
			)
			.map_err(LanguageError::from)?;
		self.work = left.nodes;
		// Requests are in the same order used by PreparedOperations::active.
		// The ledger assigns native pairs on first encounter of a descriptor.
		let matrices = closed.matrices();
		self.index(matrices.len())?;
		for (capture, _, signs) in matrices {
			self.index(capture)?;
			self.signs(signs.len(), signs.iter().copied())?;
		}
		let ids = pending.matrix_pair_ids();
		self.index(pending.preparation_report().matrix_pairs)?;
		self.index(ids.len())?;
		for pair in ids {
			self.index(pair)?;
		}
		crate::output_storage::stream(pending.output(), output_bytes, |bytes| self.bytes(bytes))?;
		Ok((self.digest.finalize(), profiles))
	}
}
