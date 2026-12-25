//! Replay primitives, compact source descriptors, schedules, and replay transforms.
mod descriptor;
mod encoding;
mod gate;
mod schedule;
mod transform;

pub use descriptor::{CompactProjector, EncodingDescriptor, EncodingErrors, EncodingLayout};
pub(crate) use descriptor::{
	fingerprint, fingerprint_word, shift_source_identity, stencil_source_identity,
};
pub use encoding::{ReplayEncoding, replay_reference};
pub(crate) use encoding::{admit_state, apply_gate, hadamard, require_finite, validate_mapping};
pub(crate) use gate::oracle_from_replay;
pub use gate::{ReplayGate, ReplayKind};
pub use schedule::{TransformSchedule, TransformStep};
pub use transform::ReplayTransform;
