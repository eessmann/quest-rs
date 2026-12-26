//! One order retains its source throughout. A candidate holds its reservation
//! through scoring and proof, then either replaces the prior block or drops.
use super::{FusionPair, Prepared, order::Product};
use crate::{
	BoundRegion, BudgetCategory, BudgetLease, BudgetLedger, Error, Instruction, MatrixPolicy,
	OccurrenceId, Operation, ProvenanceId, Result,
};
use quest_language::matrix::MatrixStorage;

/// Limits on fusion within an order, separate from request-wide search limits.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum FusionStatus {
	/// All pairs eligible under the configured width and block limits were considered.
	#[default]
	Complete,
	/// A proposal exceeded the order or program peak. Smaller pairs can still fit.
	MatrixBytes,
	/// The next product would exceed the portable matrix work allowance.
	MatrixWork,
	/// The verified order exceeded the compiled region's metadata allowance.
	ProgramBytes,
	/// No room remained to record a further rewrite.
	ProvenanceBytes,
	/// The next proof or scoring step would exceed the portable work allowance.
	ProvenanceWork,
}

#[derive(Debug, Clone, Copy, Default)]
pub(in crate::optimize) struct FusionUsage {
	pub matrix_work: usize,
	pub work: usize,
	pub peak: usize,
	pub status: FusionStatus,
}

pub(in crate::optimize) type MatrixLeases = Vec<(MatrixStorage, BudgetLease)>;

pub(in crate::optimize) struct Order<'a> {
	input: usize,
	limit: usize,
	retained: usize,
	stopped: bool,
	max_work: usize,
	max_preparation: usize,
	usage: &'a mut FusionUsage,
	request: Option<&'a BudgetLedger>,
	leases: MatrixLeases,
}

impl<'a> Order<'a> {
	pub fn new(
		source: &BoundRegion,
		max_bytes: usize,
		max_work: usize,
		max_preparation: usize,
		usage: &'a mut FusionUsage,
		request: Option<&'a BudgetLedger>,
	) -> Result<Self> {
		let input = source.matrix_bytes();
		let available = source
			.limits()
			.max_matrix_bytes
			.checked_sub(input)
			.ok_or(Error::Budget("program matrices"))?;
		let mut leases = Vec::new();
		if request.is_some() {
			leases
				.try_reserve_exact(source.instructions().len() / 2)
				.map_err(|_| Error::Budget("fusion leases"))?;
		}
		usage.peak = usage.peak.max(input);
		Ok(Self {
			input,
			limit: max_bytes.min(available),
			retained: 0,
			stopped: false,
			max_work,
			max_preparation,
			usage,
			request,
			leases,
		})
	}

	const fn stop(&mut self, reason: FusionStatus) {
		self.stopped = true;
		self.usage.status = reason;
	}

	pub fn into_leases(self) -> MatrixLeases {
		self.leases
	}

	/// Count only new buffers. The kernel's own three-buffer check includes
	/// both operands, which may already be resident or even share storage.
	fn storage(&self, pair: &FusionPair<'_>) -> Option<Storage> {
		let buffers = pair.temporary_matrices();
		let available = self.limit.checked_sub(self.retained)?;
		let result = MatrixPolicy {
			max_bytes: available,
		}
		.check(pair.dimension, buffers)
		.ok()?;
		let added = result.checked_mul(buffers)?;
		let peak = self.input.checked_add(self.retained)?.checked_add(added)?;
		Some(Storage {
			result,
			added,
			peak,
			kernel: MatrixPolicy {
				max_bytes: result.checked_mul(3)?,
			},
		})
	}

	pub fn propose(
		&mut self,
		earlier: &Instruction,
		later: &Instruction,
		max_qubits: usize,
		profitable: impl FnOnce(usize, usize) -> bool,
	) -> Result<Option<Proposal<'_, 'a>>> {
		if self.stopped {
			return Ok(None);
		}
		let work = super::prepare::proposal_work(earlier, later)?;
		let Some(total) = self
			.usage
			.work
			.checked_add(work)
			.filter(|n| *n <= self.max_preparation)
		else {
			self.stop(FusionStatus::ProvenanceWork);
			return Ok(None);
		};
		if let Some(ledger) = self.request {
			ledger.reserve(
				BudgetCategory::Verification,
				u64::try_from(work).map_err(|_| Error::Budget("fusion proposal work"))?,
				0,
			)?;
		}
		self.usage.work = total;
		let Some(pair) = FusionPair::new(earlier, later, max_qubits) else {
			return Ok(None);
		};
		let Some(storage) = self.storage(&pair) else {
			self.usage.status = FusionStatus::MatrixBytes;
			return Ok(None);
		};
		if !profitable(pair.dimension, storage.result) {
			return Ok(None);
		}
		let Some(reserved) = self.reserve(pair.dimension, storage)? else {
			return Ok(None);
		};
		reserved.compose(pair)
	}

	fn reserve(&mut self, dimension: usize, storage: Storage) -> Result<Option<Reserved<'_, 'a>>> {
		let work = dimension.checked_pow(3).and_then(|n| n.checked_mul(16));
		let Some((work, total)) = work
			.and_then(|work| Some((work, self.usage.matrix_work.checked_add(work)?)))
			.filter(|(_, total)| *total <= self.max_work)
		else {
			self.stop(FusionStatus::MatrixWork);
			return Ok(None);
		};
		let lease = self
			.request
			.map(|ledger| {
				ledger.reserve(
					BudgetCategory::Candidate,
					u64::try_from(work).map_err(|_| Error::Budget("fusion work"))?,
					u64::try_from(storage.added).map_err(|_| Error::Budget("fusion storage"))?,
				)
			})
			.transpose()?;
		self.usage.matrix_work = total;
		self.usage.peak = self.usage.peak.max(storage.peak);
		Ok(Some(Reserved {
			order: self,
			storage,
			lease,
		}))
	}
}

struct Storage {
	result: usize,
	added: usize,
	peak: usize,
	kernel: MatrixPolicy,
}

struct Reserved<'o, 'a> {
	order: &'o mut Order<'a>,
	storage: Storage,
	lease: Option<BudgetLease>,
}

impl<'o, 'a> Reserved<'o, 'a> {
	fn compose(mut self, pair: FusionPair<'_>) -> Result<Option<Proposal<'o, 'a>>> {
		let product = match pair.compose(self.storage.kernel) {
			Ok(product) => product,
			Err(Error::NonFinite) => return Ok(None),
			Err(error) => return Err(error),
		};
		if let Some(lease) = &mut self.lease {
			lease.shrink(
				u64::try_from(self.storage.result).map_err(|_| Error::Budget("fusion storage"))?,
			)?;
		}
		Ok(Some(Proposal {
			product,
			reserved: self,
		}))
	}
}

pub(in crate::optimize) struct Proposal<'o, 'a> {
	product: Product,
	reserved: Reserved<'o, 'a>,
}

impl Proposal<'_, '_> {
	pub const fn trial(&self) -> &Instruction {
		self.product.trial()
	}

	pub fn commit(
		self,
		previous: &mut Instruction,
		prepared: &mut Prepared,
		reuse: Option<OccurrenceId>,
	) -> Result<Option<[ProvenanceId; 2]>> {
		let Reserved {
			order,
			storage,
			lease,
		} = self.reserved;
		let inputs = self.product.inputs();
		let history = match prepared.history.rewrite(&inputs, prepared.graph_limit) {
			Ok(history) => history,
			Err(Error::Budget(_)) => {
				order.stop(FusionStatus::ProvenanceBytes);
				return Ok(None);
			}
			Err(error) => return Err(error),
		};
		let extends_product = prepared.trace.extends_last(previous);
		let released = if extends_product {
			let Operation::Numerical { matrix, .. } = previous.operation() else {
				return Err(Error::InvalidId);
			};
			matrix.bytes()
		} else {
			0
		};
		order.retained = order
			.retained
			.checked_sub(released)
			.and_then(|n| n.checked_add(storage.result))
			.ok_or(Error::Budget("fusion retained matrices"))?;
		let id = match reuse {
			Some(id) => id,
			None => prepared.history.allocate_occurrence()?,
		};
		*previous = prepared.trace.accept(self.product, id, history);
		if let Some(lease) = lease {
			let Operation::Numerical { matrix, .. } = previous.operation() else {
				return Err(Error::InvalidId);
			};
			if extends_product {
				order.leases.pop().ok_or(Error::InvalidId)?;
			}
			order.leases.push((matrix.storage(), lease));
		}
		Ok(Some(inputs))
	}
}
