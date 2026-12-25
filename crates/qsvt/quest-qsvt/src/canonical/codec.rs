//! The canonical bytes ranks compare a common input by.
use crate::matching::MatchingHeader;
use crate::replay::{CompactProjector, EncodingDescriptor};

/// A value with one byte encoding, streamed so that no buffer grows with it.
///
/// Two values encode equally exactly when every field that decides what they do has
/// the same bits. Floating-point fields encode as their bits, so `0.0` and `-0.0`
/// differ. Sizes and byte counts that only describe a value's own storage are left
/// out. The encoding is for comparison within one build, not for storage: it carries
/// no version.
pub trait Canonical {
	/// Pass the encoding to `sink`, in order, in chunks whose boundaries mean nothing.
	fn encode(&self, sink: &mut impl FnMut(&[u8]));
}

pub fn word(value: u64, sink: &mut impl FnMut(&[u8])) {
	sink(&value.to_le_bytes());
}
pub fn size(value: usize, sink: &mut impl FnMut(&[u8])) {
	// `usize` is never wider than 64 bits on a supported target.
	word(u64::try_from(value).unwrap_or(u64::MAX), sink);
}
pub fn float(value: f64, sink: &mut impl FnMut(&[u8])) {
	word(value.to_bits(), sink);
}
/// The length first, so that adjacent sequences cannot run into each other.
pub fn floats(values: &[f64], sink: &mut impl FnMut(&[u8])) {
	size(values.len(), sink);
	for &value in values {
		float(value, sink);
	}
}
pub fn optional(value: Option<f64>, sink: &mut impl FnMut(&[u8])) {
	sink(&[u8::from(value.is_some())]);
	if let Some(value) = value {
		float(value, sink);
	}
}

impl Canonical for MatchingHeader {
	fn encode(&self, sink: &mut impl FnMut(&[u8])) {
		let Self {
			rows,
			cols,
			system_qubits,
			color_qubits,
			num_colors,
			beta,
			alpha,
			source_identity,
			record_count,
			record_digest,
		} = *self;
		for value in [rows, cols, system_qubits, color_qubits, num_colors] {
			size(value, sink);
		}
		float(beta, sink);
		float(alpha, sink);
		word(source_identity, sink);
		size(record_count, sink);
		word(record_digest, sink);
	}
}
impl Canonical for CompactProjector {
	fn encode(&self, sink: &mut impl FnMut(&[u8])) {
		let Self {
			fixed_mask,
			fixed_value,
			logical_range,
		} = self;
		for value in [
			*fixed_mask,
			*fixed_value,
			logical_range.start,
			logical_range.end,
		] {
			size(value, sink);
		}
	}
}
impl Canonical for EncodingDescriptor {
	fn encode(&self, sink: &mut impl FnMut(&[u8])) {
		let Self {
			rows,
			cols,
			normalization,
			layout,
			left,
			right,
			errors,
			source_identity,
			construction_identity,
		} = self;
		let crate::replay::EncodingLayout {
			num_qubits,
			system_mask,
			workspace_mask,
			clean_workspace_mask,
			clean_workspace_value,
		} = *layout;
		let crate::replay::EncodingErrors {
			preparation,
			encoding,
			binary64_parameters,
		} = *errors;
		for value in [
			*rows,
			*cols,
			num_qubits,
			system_mask,
			workspace_mask,
			clean_workspace_mask,
			clean_workspace_value,
		] {
			size(value, sink);
		}
		float(*normalization, sink);
		left.encode(sink);
		right.encode(sink);
		optional(preparation, sink);
		optional(encoding, sink);
		sink(&[u8::from(binary64_parameters)]);
		word(*source_identity, sink);
		word(*construction_identity, sink);
	}
}
