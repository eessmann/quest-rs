//! Validate all instructions and ordering obligations rebuilt from a binding.
use crate::BoundRegion;
use std::sync::Arc;

pub(super) fn matches_binding(rebound: &BoundRegion, actual: &BoundRegion) -> bool {
	Arc::ptr_eq(rebound.provenance_arc(), actual.provenance_arc())
		&& rebound.dependencies() == actual.dependencies()
		&& rebound.instructions() == actual.instructions()
}
