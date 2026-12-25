//! The components of an execution envelope, for the tests that lower one ceiling at a time.
use quest::qsvt::source_transform::ExecutionEnvelope;

type Component = fn(&mut ExecutionEnvelope) -> &mut usize;
/// Each component of an envelope, under the name its rejection carries.
pub const COMPONENTS: [(&str, Component); 7] = [
	("rank work", |e| &mut e.rank_work),
	("aggregate work", |e| &mut e.aggregate_work),
	("native dispatches", |e| &mut e.native_dispatches),
	("control calls", |e| &mut e.control_calls),
	("rank application bytes", |e| &mut e.rank_application_bytes),
	("aggregate application bytes", |e| {
		&mut e.aggregate_application_bytes
	}),
	("live peak bytes", |e| &mut e.live_peak_bytes),
];
