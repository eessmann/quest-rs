//! Immutable named input history for checked routine publications.
use super::{ClassicalValue, Deserialize, ScalarValue, Serialize, ssa};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[expect(
	clippy::redundant_pub_crate,
	reason = "Keep the checked history crate-private until the coordinated compiler stage switch"
)]
pub(crate) struct InputSpecialization {
	pub(crate) input: ssa::SnapshotId,
	pub(crate) output: ssa::SnapshotId,
	pub(crate) bindings: Vec<InputBinding>,
}

/// The declared type preserves every dimension, including singleton axes.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[expect(
	clippy::redundant_pub_crate,
	reason = "Keep the checked history crate-private until the coordinated compiler stage switch"
)]
pub(crate) struct InputBinding {
	pub(crate) name: String,
	pub(crate) ty: ssa::Type,
	values: Box<[ScalarValue]>,
}

impl InputBinding {
	// The binding pass has checked the shape and charged every emitted
	// node, including its type. Grow only from actual borrowed entries.
	pub(super) fn capture(name: &str, ty: &ssa::Type, value: &ClassicalValue) -> Self {
		let mut pending = vec![value];
		let mut values = Vec::new();
		while let Some(item) = pending.pop() {
			match item {
				ClassicalValue::Scalar(leaf) => values.push(*leaf),
				ClassicalValue::Array(children) => pending.extend(children.iter().rev()),
			}
		}
		Self {
			name: name.into(),
			ty: ty.clone(),
			values: values.into_boxed_slice(),
		}
	}

	/// Row-major elements. A scalar or bit register occupies one entry.
	#[must_use]
	pub(crate) fn values(&self) -> &[ScalarValue] {
		&self.values
	}
}
