//! Independent dense matrix materialization for coherent circuits and oracles.
mod reference;
#[cfg_attr(
	not(test),
	expect(
		dead_code,
		reason = "The public finite call and QSVT builders switch together in #255."
	)
)]
pub(crate) mod routine;

pub use reference::{materialize_oracle, materialize_program};
