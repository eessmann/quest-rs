//! Consuming compiler stages for the shared structured language profile.
#[expect(
	clippy::redundant_pub_crate,
	reason = "Shared only by structured submodules; not re-exported by lib.rs"
)]
pub(super) use quest_language::{
	SourceId, SourceMap, SourceSnapshot,
	classical::ScalarValue,
	semantic::{self, CompileLimits, TypedModule},
	ssa, syntax,
};
mod artifact;
mod coherent;
mod constructed;
#[cfg(test)]
mod edit;
mod exact;
mod lowered;
mod pipeline;
mod specialize;
mod storage;
mod terminal;
mod verified;
#[cfg(any(feature = "workers", feature = "synthesis"))]
mod workers;

pub use artifact::{
	AngleData, ArtifactError, ArtifactLimits, CompilationEvidence, EvidenceScope,
	FiniteSourceEvidence, HistoryEvidence, OccurrenceEvidence,
};
pub use coherent::coherent_region_from_parts;
pub use constructed::{Constructed, MacroLocation};
pub use exact::{
	StructuredOccurrence, StructuredQuantumError, StructuredQuantumOptions,
	StructuredQuantumReport, StructuredQuantumRewrite,
};
use lowered::source_storage;
pub use lowered::{Executable, StructuredResources};
pub use pipeline::*;
pub use specialize::{InputBinding, InputSpecialization};
pub use terminal::*;
pub use verified::CompiledTargetParts;
pub use verified::Verified;
#[cfg(any(feature = "workers", feature = "synthesis"))]
pub use workers::*;

/// One executable program family; transitions consume the preceding stage.
#[derive(Debug, Clone)]
pub struct Program<S> {
	pub(super) state: S,
}
