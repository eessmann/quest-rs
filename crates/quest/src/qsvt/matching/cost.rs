//! Checked whole-register ceilings for the fixed 64-pair matching router.
use crate::{Error, Result, qsvt::source_transform::ExecutionEnvelope};

/// What the ceilings of one matching apply depend on.
///
/// Complete ceilings, before outer controls can skip active rounds. Native MPI
/// protocol/validation traffic and allocator metadata are excluded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MatchingExecutionCost {
	/// Qubits of the whole register.
	pub width: usize,
	pub ranks: usize,
	/// The flag target's bit in the register.
	pub flag: usize,
	pub color_qubits: usize,
	/// Records of the whole matching, over all shards.
	pub records: usize,
}
fn add(a: usize, b: usize) -> Result<usize> {
	a.checked_add(b).ok_or(Error::Overflow)
}
fn mul(a: usize, b: usize) -> Result<usize> {
	a.checked_mul(b).ok_or(Error::Overflow)
}
impl MatchingExecutionCost {
	/// The matching's own flows. The live peak is zero: only the ledger knows it.
	/// # Errors
	/// Rejects inconsistent shape and checked count/work overflow.
	pub fn admit(self) -> Result<ExecutionEnvelope> {
		let Self {
			width,
			ranks,
			flag,
			color_qubits,
			records,
		} = self;
		let dimension = u32::try_from(width)
			.ok()
			.and_then(|width| 1_usize.checked_shl(width))
			.ok_or(Error::Overflow)?;
		if !ranks.is_power_of_two()
			|| ranks > dimension
			|| !flag.is_power_of_two()
			|| flag >= dimension
			|| color_qubits > width
		{
			return Err(Error::Value("invalid matching execution shape"));
		}
		let local = dimension.checked_div(ranks).ok_or(Error::Overflow)?;
		let candidates = if flag < local { local / 2 } else { local };
		let owners = if flag < local { ranks } else { ranks / 2 };
		let batches = mul(owners, candidates.div_ceil(64))?;
		let peers = ranks.checked_sub(1).ok_or(Error::Overflow)?;
		// Each rank sends, and receives, no more than this.
		let wire = mul(mul(mul(4, batches)?, peers)?, 5128)?;
		let search = usize::try_from(add(records, 1)?.ilog2()).map_err(|_| Error::Overflow)?;
		// Four peer packet passes (<=128 packets), layout loops, key sort/search,
		// coefficient rotation and bounds checks; generous scalar-operation envelope.
		let round = mul(mul(8192, add(ranks, 1)?)?, add(add(width, search)?, 1)?)?;
		let work = add(
			add(mul(mul(64, local)?, add(width, 1)?)?, mul(batches, round)?)?,
			mul(1024, width)?,
		)?;
		let full_passes = add(mul(2, color_qubits)?, 2)?;
		Ok(ExecutionEnvelope {
			rank_work: work,
			aggregate_work: mul(ranks, work)?,
			// Hadamards, local clones and indexed read/write calls; not backend kernels.
			native_dispatches: add(full_passes, mul(2, batches)?)?,
			// Router count/frame exchanges and emptiness agreements.
			control_calls: add(batches, mul(mul(8, batches)?, peers)?)?,
			rank_application_bytes: wire,
			aggregate_application_bytes: mul(ranks, wire)?,
			live_peak_bytes: 0,
		})
	}
}
