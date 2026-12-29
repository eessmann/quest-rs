//! The routine record has its own bounded reader. Apply the evidence allowance
//! only to the remaining metadata, including before recursive deserialization.
use super::super::{CONVENTIONS, EVIDENCE_BYTE_ALLOWANCE, Envelope, digest};
use super::{ArtifactError, ArtifactLimits, CompileLimits, Result, invalid};
use serde::{
	Deserialize, Serialize,
	de::{DeserializeOwned, IgnoredAny},
};

use super::Budget;
impl Budget {
	pub(super) fn text(&mut self, bytes: usize) -> Result<()> {
		// A work unit covers a single block of SHA-256 or a linear scan of that size.
		self.work(bytes.div_ceil(64))
	}
	pub(super) const fn release(&mut self, count: usize) {
		self.0.storage_bytes = self.0.storage_bytes.saturating_add(count);
	}

	fn envelope(&mut self, encoded: usize) -> Result<usize> {
		// Outer input remains borrowed. Reserve simultaneous envelope strings,
		// escape scratch including growth, its digest, and parser bookkeeping.
		self.reserve(encoded)?;
		let temporary = encoded
			.checked_mul(5)
			.and_then(|n| n.checked_add(1024))
			.ok_or(ArtifactError::Budget)?;
		self.reserve(temporary)?;
		self.text(encoded)?;
		self.text(encoded)?;
		Ok(temporary)
	}

	fn metadata(&mut self, payload: usize, program: usize) -> Result<()> {
		let metadata = payload.checked_sub(program).ok_or(ArtifactError::Budget)?;
		self.reserve(
			metadata
				.checked_mul(EVIDENCE_BYTE_ALLOWANCE)
				.ok_or(ArtifactError::Budget)?,
		)?;
		self.work(metadata)?;
		self.text(payload)?;
		self.text(program)?;
		self.check(program / 2)
	}
}

fn intersect(left: CompileLimits, right: CompileLimits) -> CompileLimits {
	CompileLimits {
		nodes: left.nodes.min(right.nodes),
		storage_bytes: left.storage_bytes.min(right.storage_bytes),
		slots: left.slots.min(right.slots),
		blocks: left.blocks.min(right.blocks),
		qubits: left.qubits.min(right.qubits),
		call_depth: left.call_depth.min(right.call_depth),
	}
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "CompileLimits", deny_unknown_fields)]
struct StoredLimits {
	nodes: usize,
	blocks: usize,
	slots: usize,
	storage_bytes: usize,
	qubits: usize,
	call_depth: usize,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Payload<'a, M> {
	program: &'a str,
	#[serde(with = "StoredLimits")]
	limits: CompileLimits,
	records: M,
}

pub(super) struct Decoded<M> {
	pub(super) bytes: Vec<u8>,
	pub(super) records: M,
	pub(super) budget: Budget,
	pub(super) limits: CompileLimits,
}

pub(super) fn decode<M: DeserializeOwned>(
	encoded: &str,
	cap: ArtifactLimits,
	needed: u32,
) -> Result<Decoded<M>> {
	#[derive(Deserialize)]
	struct Header {
		version: u32,
	}
	if encoded.len() > cap.bytes {
		return Err(ArtifactError::Budget);
	}
	let mut budget = Budget(cap.bounded());
	let temporary = budget.envelope(encoded.len())?;
	let version = serde_json::from_str::<Header>(encoded)
		.map_err(invalid)?
		.version;
	if version != needed {
		return Err(ArtifactError::Incompatible {
			found: version,
			needed,
		});
	}

	let envelope: Envelope = serde_json::from_str(encoded).map_err(invalid)?;
	if envelope.conventions != CONVENTIONS {
		return Err(ArtifactError::IncompatibleConventions);
	}
	let payload = &envelope.payload;
	budget.text(payload.len())?;
	if envelope.digest != digest(payload) {
		return Err(ArtifactError::Integrity);
	}
	budget.text(payload.len())?;
	let preview: Payload<'_, IgnoredAny> = serde_json::from_str(payload).map_err(invalid)?;
	// Transfer storage constrains this load only. Future operations retain
	// the intersection of compilation ceilings independently of it.
	let retained = intersect(cap.compile, preview.limits);
	let limits = intersect(cap.bounded(), retained);
	// Tighter stored limits apply to the work and memory already incurred.
	budget.reserve(
		cap.bounded()
			.storage_bytes
			.saturating_sub(limits.storage_bytes),
	)?;
	budget.work(cap.compile.nodes.saturating_sub(limits.nodes))?;
	budget.0 = intersect(budget.0, limits);
	budget.metadata(payload.len(), preview.program.len())?;
	let parsed: Payload<'_, M> = serde_json::from_str(payload).map_err(invalid)?;
	let bytes = unhex(parsed.program)?;
	// Charge the spare capacity only. The reader owns the length charge.
	budget.reserve(bytes.capacity().saturating_sub(bytes.len()))?;
	let records = parsed.records;
	drop(envelope);
	budget.release(temporary);
	Ok(Decoded {
		bytes,
		records,
		budget,
		limits: retained,
	})
}

pub(super) fn encode<M: Serialize>(
	bytes: Vec<u8>,
	records: M,
	limits: ArtifactLimits,
	version: u32,
	mut budget: Budget,
) -> Result<String> {
	let length = bytes.len().checked_mul(2).ok_or(ArtifactError::Budget)?;
	if length > limits.bytes {
		return Err(ArtifactError::Budget);
	}
	budget.reserve(length)?;
	budget.text(length)?;
	let program = hex(&bytes)?;
	let capacity = bytes.capacity();
	drop(bytes);
	budget.release(capacity);
	let payload = write_json(
		&Payload {
			program: &program,
			records,
			limits: limits.compile,
		},
		limits.bytes,
		&mut budget,
	)?;
	drop(program);
	budget.release(length);
	budget.text(payload.len())?;
	budget.reserve(1024)?;
	let envelope = Envelope {
		version,
		conventions: CONVENTIONS.into(),
		digest: digest(&payload),
		payload,
	};
	let encoded = write_json(&envelope, limits.bytes, &mut budget)?;
	// The persistent compiler ceiling must at least permit the reader's
	// framing and metadata allocation. Use only measured lengths here.
	let mut read = Budget(limits.compile);
	read.envelope(encoded.len())?;
	read.text(envelope.payload.len())?;
	read.text(envelope.payload.len())?;
	read.metadata(envelope.payload.len(), length)?;
	Ok(encoded)
}

fn write_json(value: &impl Serialize, limit: usize, budget: &mut Budget) -> Result<String> {
	// Measure before allocating the exact output. No growth overlaps or
	// retained spare capacity in the returned string.
	let count = super::super::serialized_size(value)?;
	if count > limit {
		return Err(ArtifactError::Budget);
	}
	budget.reserve(count)?;
	budget.text(count)?;
	budget.text(count)?;
	let mut output = Vec::new();
	output
		.try_reserve_exact(count)
		.map_err(|_| ArtifactError::Budget)?;
	serde_json::to_writer(&mut output, value).map_err(invalid)?;
	String::from_utf8(output).map_err(invalid)
}
fn hex(bytes: &[u8]) -> Result<String> {
	let mut text = String::new();
	text.try_reserve_exact(bytes.len().checked_mul(2).ok_or(ArtifactError::Budget)?)
		.map_err(|_| ArtifactError::Budget)?;
	for &byte in bytes {
		for digit in [byte >> 4, byte & 15] {
			text.push(char::from_digit(digit.into(), 16).ok_or_else(|| invalid("invalid digit"))?);
		}
	}
	Ok(text)
}
fn unhex(program: &str) -> Result<Vec<u8>> {
	fn digit(byte: u8) -> Result<u8> {
		match byte {
			b'0'..=b'9' => Ok(byte.abs_diff(b'0')),
			b'a'..=b'f' => Ok(byte.abs_diff(b'a').saturating_add(10)),
			_ => Err(invalid("invalid program digit")),
		}
	}
	let (pairs, tail) = program.as_bytes().as_chunks::<2>();
	if !tail.is_empty() {
		return Err(invalid("truncated program"));
	}
	let mut bytes = Vec::new();
	bytes
		.try_reserve_exact(pairs.len())
		.map_err(|_| ArtifactError::Budget)?;
	for &[hi, lo] in pairs {
		bytes.push((digit(hi)? << 4) | digit(lo)?);
	}
	Ok(bytes)
}
