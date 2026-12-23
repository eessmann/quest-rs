//! What one apply may use, as one composable value and one ceiling (ADR-0005).
use super::part::word;
use crate::{
	collective::CommonInput,
	qsvt::{Error, Result},
};

/// Checked upper bounds on what one apply may use, computed before any state changes.
///
/// These are ceilings from a cost model, not measurements. Traffic counts the
/// application's own messages: the enclosing step's fixed agreements, the MPI protocol
/// and `QuEST`'s internal communication are excluded.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ExecutionEnvelope {
	/// Scalar operations of the busiest rank.
	pub rank_work: usize,
	/// Scalar operations over all ranks.
	pub aggregate_work: usize,
	/// Native calls each rank dispatches.
	pub native_dispatches: usize,
	/// Collective or paired control calls each rank takes part in.
	pub control_calls: usize,
	/// Application bytes one rank sends; it receives no more than this either.
	pub rank_application_bytes: usize,
	/// Application bytes all ranks send.
	pub aggregate_application_bytes: usize,
	/// The ledger's bytes on this rank while the apply runs.
	pub live_peak_bytes: usize,
}
impl ExecutionEnvelope {
	const UNCAPPED: Self = Self {
		rank_work: usize::MAX,
		aggregate_work: usize::MAX,
		native_dispatches: usize::MAX,
		control_calls: usize::MAX,
		rank_application_bytes: usize::MAX,
		aggregate_application_bytes: usize::MAX,
		live_peak_bytes: usize::MAX,
	};
	/// The same native work on each of `ranks` ranks, with no traffic. `None` on overflow.
	pub(in crate::qsvt) fn on_every_rank(
		rank_work: usize,
		native_dispatches: usize,
		ranks: usize,
	) -> Option<Self> {
		Some(Self {
			rank_work,
			aggregate_work: rank_work.checked_mul(ranks)?,
			native_dispatches,
			..Self::default()
		})
	}
	/// This envelope followed by `next`: work, dispatches and traffic add up, and the
	/// live peak is the larger of the two.
	///
	/// # Errors
	/// Overflow of any sum.
	pub fn then(self, next: Self) -> Result<Self> {
		let add = |a: usize, b: usize| a.checked_add(b).ok_or(crate::Error::Overflow);
		Ok(Self {
			rank_work: add(self.rank_work, next.rank_work)?,
			aggregate_work: add(self.aggregate_work, next.aggregate_work)?,
			native_dispatches: add(self.native_dispatches, next.native_dispatches)?,
			control_calls: add(self.control_calls, next.control_calls)?,
			rank_application_bytes: add(self.rank_application_bytes, next.rank_application_bytes)?,
			aggregate_application_bytes: add(
				self.aggregate_application_bytes,
				next.aggregate_application_bytes,
			)?,
			live_peak_bytes: self.live_peak_bytes.max(next.live_peak_bytes),
		})
	}
	/// Each component under the name a rejection reports it by.
	const fn components(&self) -> [(&'static str, usize); 7] {
		[
			("rank work", self.rank_work),
			("aggregate work", self.aggregate_work),
			("native dispatches", self.native_dispatches),
			("control calls", self.control_calls),
			("rank application bytes", self.rank_application_bytes),
			(
				"aggregate application bytes",
				self.aggregate_application_bytes,
			),
			("live peak bytes", self.live_peak_bytes),
		]
	}
}

/// The ceiling an owner checks each apply it is asked for against.
///
/// Limits are stored at preparation. Only the apply the caller invoked checks them, once,
/// on its whole composed envelope: a part's own limits govern its standalone apply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExecutionLimits {
	/// No component of an admitted envelope is larger than this one's.
	pub ceiling: ExecutionEnvelope,
}
impl Default for ExecutionLimits {
	/// Uncapped.
	fn default() -> Self {
		Self {
			ceiling: ExecutionEnvelope::UNCAPPED,
		}
	}
}
impl ExecutionLimits {
	/// These limits as a common input.
	pub(in crate::qsvt) fn encode(&self, sink: &mut CommonInput<'_>) {
		for (_, ceiling) in self.ceiling.components() {
			sink.write_bytes(&word(ceiling).to_le_bytes());
		}
	}
	/// Return `envelope` if no component exceeds the ceiling's.
	///
	/// # Errors
	/// [`Error::Ceiling`] for the first component that does.
	pub fn admit(&self, envelope: ExecutionEnvelope) -> Result<ExecutionEnvelope> {
		for ((component, required), (_, ceiling)) in envelope
			.components()
			.into_iter()
			.zip(self.ceiling.components())
		{
			if required > ceiling {
				return Err(Error::Ceiling {
					component,
					required,
					ceiling,
				});
			}
		}
		Ok(envelope)
	}
}
