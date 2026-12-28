//! Stream each checked call twice. A failed admission spends the reserved
//! work. A successful admission pays for all visits before the first leaf.
//! The write pass already holds the measured work and peak scratch.
use super::{BudgetCategory, Error, Result, TraceWriter};
use crate::GateAction;
use quest_language::{
	routine::BoundInvocation,
	vm::{
		FiniteReplay, GateRequest, MatrixHandler, MatrixRequest, NestedCall, QuantumBackend,
		RuntimeCause,
	},
};

fn bytes(value: usize) -> Result<u64> {
	u64::try_from(value).map_err(|_| Error::StorageLimit)
}

fn failure(cause: RuntimeCause<Error>) -> Error {
	match cause {
		RuntimeCause::Backend(error) => error,
		RuntimeCause::Angle(error) => error.into(),
		RuntimeCause::StepLimit => Error::WorkLimit,
		RuntimeCause::StorageLimit | RuntimeCause::Allocation => Error::StorageLimit,
		_ => Error::Unsupported("communication trace call"),
	}
}

impl TraceWriter<'_> {
	fn boundary(&mut self, event: NestedCall<'_>) -> Result<()> {
		match event {
			NestedCall::Enter {
				targets,
				controls,
				adjoint,
			} => {
				self.visit()?;
				self.token(5)?;
				self.targets(targets.iter().copied())?;
				self.controls(controls.iter().map(|c| (c.qubit, c.positive)))?;
				self.token(u64::from(adjoint))
			}
			NestedCall::Leave => self.token(6),
		}
	}

	pub(super) fn call(&mut self, call: &BoundInvocation) -> Result<()> {
		self.visit()?;
		let symbolic = call.symbolic();
		self.open(
			symbolic.targets(),
			symbolic.controls(),
			symbolic.is_adjoint(),
		)?;
		match self {
			Self::Count {
				ledger, scratch, ..
			} => {
				let ledger = *ledger;
				let (limit, allowance) = ledger.pass_work(usize::MAX)?;
				let replay = FiniteReplay::new(call, limit)?;
				let (_, remaining) = ledger.remaining()?;
				let sizing = replay.sizing_bytes();
				let mut lease = ledger.reserve(BudgetCategory::Verification, 0, bytes(sizing)?)?;
				let storage = replay
					.storage_bytes(usize::try_from(remaining).map_err(|_| Error::StorageLimit)?)?;
				ledger.extend(&mut lease, bytes(storage.saturating_sub(sizing))?)?;
				*scratch = (*scratch).max(storage);
				let steps = replay
					.run(limit, storage, self, Some(Self::boundary), |actual| {
						allowance.commit(u64::try_from(actual).map_err(|_| Error::WorkLimit)?)
					})
					.map_err(|error| failure(error.cause))?;
				if let Self::Count { work, .. } = self {
					*work = work
						.checked_add(u64::try_from(steps).map_err(|_| Error::WorkLimit)?)
						.ok_or(Error::WorkLimit)?;
				}
			}
			Self::Write(_, budget) => {
				let limit = budget.work;
				let scratch = budget.scratch;
				let replay = FiniteReplay::new(call, limit)?;
				let used = replay
					.run(limit, scratch, self, Some(Self::boundary), |_| Ok(()))
					.map_err(|error| failure(error.cause))?;
				if let Self::Write(_, remaining) = self {
					remaining.work = limit.checked_sub(used).ok_or(Error::WorkLimit)?;
				}
			}
		}
		self.token(6)
	}
}

impl QuantumBackend for TraceWriter<'_> {
	type Error = Error;

	const MATRIX: Option<MatrixHandler<Self>> = Some(|writer, request: MatrixRequest<'_>| {
		writer.operator(
			request.matrix,
			request.adjoint,
			request.targets.iter().copied(),
			request.controls.iter().map(|c| (c.qubit, c.positive)),
		)
	});

	fn apply_gate(&mut self, request: GateRequest<'_>) -> Result<()> {
		let controls = request.controls.iter().map(|c| (c.qubit, c.positive));
		match request.action()? {
			GateAction::Gate(gate) => self.gate(&gate, request.targets.iter().copied(), controls),
			GateAction::GlobalPhase(radians) => self.phase(radians, controls),
		}
	}
	fn measure(&mut self, _: usize) -> Result<bool> {
		Err(Error::Unsupported("dynamic communication trace"))
	}
	fn reset(&mut self, _: usize) -> Result<()> {
		Err(Error::Unsupported("dynamic communication trace"))
	}
	fn barrier(&mut self, _: &[usize]) -> Result<()> {
		Err(Error::Unsupported("source barrier in coherent call"))
	}
}
