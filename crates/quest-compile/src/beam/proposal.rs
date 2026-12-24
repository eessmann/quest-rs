//! Typed candidate proposals separating exact, bound and approximate evidence.
#[cfg(feature = "workers")]
use crate::RBig;
use crate::{
	BoundRegion, BudgetLease, ExactOptions, ExactPasses, LinearCandidateStrategy, LinearOptions,
	LinearPasses, ParityOptions, ParityPasses, PassClaim, QuantumRegion, Result,
};

#[derive(Clone, Copy)]
pub(super) enum LocalGenerator {
	Exact,
	Gaussian,
	Pmh,
	Parity(usize),
}

impl LocalGenerator {
	pub(super) const fn work_ceiling(self) -> u64 {
		match self {
			Self::Exact => 4_000_000,
			Self::Gaussian | Self::Pmh | Self::Parity(_) => 1_000_000,
		}
	}

	pub(super) fn run(
		self,
		source: &QuantumRegion,
		maximum_work: usize,
		maximum_output: usize,
		max_bytes: usize,
	) -> Result<(QuantumRegion, usize, PassClaim)> {
		match self {
			Self::Exact => {
				let (candidate, report) =
					source.clone().optimize_exact_with_options(ExactOptions {
						max_work: maximum_work.min(4_000_000),
						max_bytes,
					})?;
				Ok((candidate, report.work, report.claim().kind()))
			}
			Self::Gaussian | Self::Pmh => {
				let strategy = if matches!(self, Self::Gaussian) {
					LinearCandidateStrategy::Gaussian
				} else {
					LinearCandidateStrategy::Pmh
				};
				let options = LinearOptions {
					max_work: maximum_work.min(1_000_000),
					max_bytes,
					..LinearOptions::default()
				};
				let (candidate, report) = source.clone().resynthesize_linear_candidate(
					options,
					strategy,
					maximum_output,
				)?;
				Ok((candidate, report.work, report.claim().kind()))
			}
			Self::Parity(offset) => {
				let options = ParityOptions {
					linear: LinearOptions {
						max_work: maximum_work.min(1_000_000),
						max_bytes,
						..LinearOptions::default()
					},
					..ParityOptions::default()
				};
				let (candidate, report) =
					source
						.clone()
						.parity_candidate_from(offset, options, maximum_output)?;
				Ok((candidate, report.work, report.claim().kind()))
			}
		}
	}
}

/// Each generator family produces a distinct proposal carrying its own lease
/// and proof type. Approximate variants cannot carry an arbitrary exact claim.
pub(super) enum Proposal {
	LocalIdeal {
		parent: usize,
		source: QuantumRegion,
		kind: PassClaim,
		lease: BudgetLease,
	},
	BoundParity {
		parent: usize,
		bound: BoundRegion,
		kind: PassClaim,
		lease: BudgetLease,
	},
	#[cfg(feature = "workers")]
	Zx {
		parent: usize,
		source: QuantumRegion,
		certificates: Vec<crate::ExactRegionCertificate>,
		kind: PassClaim,
		lease: BudgetLease,
		proof: BudgetLease,
	},
	#[cfg(feature = "workers")]
	ExactMitm {
		parent: usize,
		source: QuantumRegion,
		certificate: crate::ExactRegionCertificate,
		kind: PassClaim,
		lease: BudgetLease,
		proof: BudgetLease,
	},
	#[cfg(feature = "workers")]
	RotationSynthesis {
		parent: usize,
		source: QuantumRegion,
		certificate: crate::RotationCertificate,
		next_error: RBig,
		lease: BudgetLease,
		proof: BudgetLease,
		arithmetic: BudgetLease,
	},
	#[cfg(feature = "workers")]
	ApproxMitm {
		parent: usize,
		source: QuantumRegion,
		certificate: crate::ApproxRegionCertificate,
		next_error: RBig,
		lease: BudgetLease,
		proof: BudgetLease,
	},
}
