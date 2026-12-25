//! Causal time discretization, representations and reference solves.

// libtest omits the crate name from its exact filter. Derive the remaining
// path at the call site so moving a module cannot silently run zero MPI tests.
#[cfg(all(test, feature = "distributed"))]
macro_rules! child_test {
	($test:ident) => {{
		let _ = $test;
		concat!(module_path!(), "::", stringify!($test))
			.strip_prefix(concat!(env!("CARGO_CRATE_NAME"), "::"))
			.ok_or("invalid MPI child test module path")?
	}};
}

#[cfg(feature = "distributed")]
pub mod box_kvn_history;
pub mod classical_history;
#[cfg(feature = "distributed")]
pub mod distributed_history;
pub mod history;
pub mod history_spectrum;
mod lu;
pub mod paired_history;
pub mod stream_history;
pub mod temporal_layout;
