//! Explicit, bounded compiled publications. Digests detect corruption, not equivalence.
use super::super::{
	CompileLimits, Constructed, Executable, InputSpecialization, LanguageError, MacroLocation,
	Program, ScalarValue, SourceMap, TypedModule, ssa, syntax,
};
use crate::{Operation, OracleFragment, QuantumPayload};
use quest_language::semantic::{STORAGE_VERSION, incompatible_storage_version};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

#[expect(
	clippy::format_collect,
	reason = "The fixed 32-byte digest has bounded formatting allocation"
)]
fn digest(value: &str) -> String {
	Sha256::digest(value.as_bytes())
		.iter()
		.map(|byte| format!("{byte:02x}"))
		.collect()
}
const CONVENTIONS: &str = "quest-ssa;target0-lsb;full-phase;signed-controls;binary64-captures;exact-affine-distinct;portable";
#[derive(Debug, Clone, Copy)]
pub struct ArtifactLimits {
	pub bytes: usize,
	pub compile: CompileLimits,
	pub matrix_bytes: usize,
}
impl Default for ArtifactLimits {
	fn default() -> Self {
		Self {
			bytes: 64 * 1024 * 1024,
			compile: CompileLimits::default(),
			matrix_bytes: 64 * 1024 * 1024,
		}
	}
}
#[derive(Debug, thiserror::Error)]
pub enum ArtifactError {
	#[error(
		"incompatible compiled artifact (found version {found}, need version {needed}). Please rebuild from source"
	)]
	Incompatible { found: u32, needed: u32 },
	#[error("incompatible compiled artifact conventions. Please rebuild from source")]
	IncompatibleConventions,
	#[error("compiled artifact integrity mismatch")]
	Integrity,
	#[error("compiled artifact exceeds its resource limits")]
	Budget,
	#[error("invalid compiled artifact: {0}")]
	Invalid(String),
	#[error(transparent)]
	Language(#[from] LanguageError),
	#[error(transparent)]
	Circuit(#[from] crate::Error),
}
pub(super) type Result<T> = std::result::Result<T, ArtifactError>;
pub(super) fn invalid(error: impl std::fmt::Display) -> ArtifactError {
	ArtifactError::Invalid(error.to_string())
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
	version: u32,
	conventions: String,
	digest: String,
	payload: String,
}

impl Envelope {
	fn decode(encoded: &str) -> Result<Self> {
		let decoded = serde_json::from_str::<Self>(encoded);
		let version = decoded.as_ref().ok().map(|envelope| envelope.version);
		if let Some(found) = incompatible_storage_version(encoded, version) {
			return Err(ArtifactError::Incompatible {
				found,
				needed: STORAGE_VERSION,
			});
		}
		let envelope = decoded.map_err(invalid)?;
		if envelope.conventions != CONVENTIONS {
			return Err(ArtifactError::IncompatibleConventions);
		}
		if envelope.digest != digest(&envelope.payload) {
			return Err(ArtifactError::Integrity);
		}
		Ok(envelope)
	}
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Publication {
	source: syntax::Module,
	program: ssa::Program,
	publisher: ssa::SnapshotId,
	previous: Vec<ssa::SnapshotId>,
	captures: Vec<ScalarValue>,
	exact: BTreeMap<usize, AngleData>,
	payloads: BTreeMap<usize, PayloadData>,
	oracles: BTreeMap<usize, OracleData>,
	sources: SourceMap,
	locations: Vec<MacroLocation>,
	limits: CompileLimits,
	finite_sources: Vec<FiniteSourceEvidence>,
	evidence: Vec<CompilationEvidence>,
	specializations: Vec<InputSpecialization>,
	claims: Vec<crate::PortableClaimEntry>,
}
mod encoding;
mod evidence;

pub use encoding::AngleData;
use encoding::{MatrixData, OracleData, OracleOperation, PayloadData};
use evidence::validate_evidence;
pub use evidence::{
	CompilationEvidence, EvidenceScope, FiniteSourceEvidence, HistoryEvidence, OccurrenceEvidence,
};

impl Program<Executable> {
	/// Export original source authority, independently of optimized executable SSA.
	/// Host captures and native payloads are rejected when QASM cannot represent them.
	/// # Errors
	/// Rejects invalid semantic candidates, incompatible interfaces, and configured resource limits.
	pub fn export_source(
		&self,
		limits: quest_language::qasm::ExportLimits,
	) -> quest_language::qasm::Result<String> {
		quest_language::qasm::export_syntax(self.syntax(), limits)
	}
	/// Export a versioned compiled publication, retaining the executable graph and capture banks.
	/// # Errors
	/// Rejects invalid semantic candidates, incompatible interfaces, and configured resource limits.
	#[allow(clippy::too_many_lines)]
	pub fn export_compiled(&self, limits: ArtifactLimits) -> Result<String> {
		let retained = self.state.verified.retained_bytes()?;
		let matrix_copies = self.quantum_payloads().values().try_fold(0usize, |n, p| {
			n.checked_add(match p {
				QuantumPayload::Matrix { matrix, .. } => matrix.bytes(),
				QuantumPayload::Channel(channel) => channel
					.operators()
					.iter()
					.try_fold(0usize, |n, m| n.checked_add(m.bytes()))
					.ok_or(ArtifactError::Budget)?,
			})
			.ok_or(ArtifactError::Budget)
		})?;
		let oracle_copies = self.oracle_captures().values().try_fold(0usize, |n, o| {
			n.checked_add(oracle_export_storage(o, 0)?)
				.ok_or(ArtifactError::Budget)
		})?;
		let matrix_copies = matrix_copies
			.checked_add(oracle_copies)
			.ok_or(ArtifactError::Budget)?;
		let peak = retained
			.checked_mul(8)
			.and_then(|n| matrix_copies.checked_mul(4).and_then(|m| n.checked_add(m)))
			.ok_or(ArtifactError::Budget)?;
		if peak > limits.bytes.min(limits.compile.storage_bytes) {
			return Err(ArtifactError::Budget);
		}

		if self.state.verified.retained_bytes()? > limits.bytes {
			return Err(ArtifactError::Budget);
		}
		let mut finite_sources = self.state.verified.state.artifact_sources.clone();
		if let Some(origin) = self.finite_origin() {
			finite_sources.push(FiniteSourceEvidence::encode(
				origin,
				AngleData::affine_target,
			)?);
		}
		for origin in self.embedded_regions() {
			finite_sources.push(FiniteSourceEvidence::encode(
				origin,
				AngleData::affine_target,
			)?);
		}
		let exact = self
			.exact_captures()
			.iter()
			.map(|(id, angle)| {
				Ok((
					*id,
					AngleData::affine_target(
						&angle.evaluate_target(&BTreeMap::new()).map_err(invalid)?.1,
					),
				))
			})
			.collect::<Result<_>>()?;
		if self
			.ssa()
			.program()
			.regions
			.iter()
			.any(|region| region.terminal_fused)
		{
			return Err(ArtifactError::Invalid(
				"cannot export a target-fused region in a portable artifact".into(),
			));
		}
		let claims = self.provenance().export_entries()?;
		let publication = Publication {
			source: self.syntax().clone(),
			program: self.ssa().program().clone(),
			publisher: self.ssa().snapshot(),
			previous: self.state.verified.state.artifact_publishers.clone(),
			captures: self.captures().to_vec(),
			exact,
			payloads: self
				.quantum_payloads()
				.iter()
				.map(|(id, p)| (*id, PayloadData::encode(p)))
				.collect(),
			oracles: self
				.oracle_captures()
				.iter()
				.map(|(id, p)| Ok((*id, OracleData::encode(p)?)))
				.collect::<Result<_>>()?,
			sources: self.sources().clone(),
			locations: self.locations().to_vec(),
			limits: limits.compile,
			finite_sources,
			evidence: self.state.verified.state.compilation_evidence.clone(),
			specializations: self.state.verified.state.specializations.clone(),
			claims,
		};
		let proof_limits = ArtifactLimits {
			bytes: limits
				.bytes
				.min(limits.compile.storage_bytes)
				.checked_sub(peak)
				.ok_or(ArtifactError::Budget)?,
			..limits
		};
		for source in &publication.finite_sources {
			source.validate(limits.compile, limits.compile.nodes)?;
			for certificate in &source.certificates {
				validate_evidence(certificate, proof_limits)?;
			}
		}
		let payload = bounded_json(&publication, limits.bytes)?;
		if payload.len() > limits.bytes {
			return Err(ArtifactError::Budget);
		}
		let envelope = Envelope {
			version: STORAGE_VERSION,
			conventions: CONVENTIONS.into(),
			digest: digest(&payload),
			payload,
		};
		let encoded = bounded_json(&envelope, limits.bytes)?;
		if encoded.len() > limits.bytes {
			return Err(ArtifactError::Budget);
		}
		Ok(encoded)
	}
	/// Load and independently verify a compiled publication; source is never substituted for SSA.
	/// # Errors
	/// Rejects invalid semantic candidates, incompatible interfaces, and configured resource limits.
	pub fn load_compiled(encoded: &str, limits: ArtifactLimits) -> Result<Self> {
		if encoded.len() > limits.bytes {
			return Err(ArtifactError::Budget);
		}
		// A conservative fixed-layout DTO/Vec/String and simultaneous reconstruction bound,
		// checked before either deserializer can allocate. No decoded item is more compact than
		// its JSON token by this factor; matrix admission scratch is charged separately below.
		let decoded_bytes = encoded
			.len()
			.checked_mul(128)
			.ok_or(ArtifactError::Budget)?;
		if decoded_bytes > limits.bytes.min(limits.compile.storage_bytes) {
			return Err(ArtifactError::Budget);
		}
		let envelope = Envelope::decode(encoded)?;
		let p: Publication = serde_json::from_str(&envelope.payload).map_err(invalid)?;
		p.validate_angles()?;
		let compile = CompileLimits {
			nodes: p.limits.nodes.min(limits.compile.nodes),
			blocks: p.limits.blocks.min(limits.compile.blocks),
			slots: p.limits.slots.min(limits.compile.slots),
			storage_bytes: p.limits.storage_bytes.min(limits.compile.storage_bytes),
			qubits: p.limits.qubits.min(limits.compile.qubits),
			call_depth: p.limits.call_depth.min(limits.compile.call_depth),
		};
		let matrix_work = p.reconstruction_bytes()?;
		if matrix_work > limits.matrix_bytes
			|| decoded_bytes
				.checked_add(matrix_work)
				.ok_or(ArtifactError::Budget)?
				> compile.storage_bytes.min(limits.bytes)
		{
			return Err(ArtifactError::Budget);
		}
		let proof_limits = ArtifactLimits {
			bytes: limits
				.bytes
				.min(compile.storage_bytes)
				.checked_sub(decoded_bytes)
				.and_then(|n| n.checked_sub(matrix_work))
				.ok_or(ArtifactError::Budget)?,
			compile,
			..limits
		};
		for evidence in &p.evidence {
			if let crate::EvidenceLocation::Finite { .. } = evidence.location {
				return Err(invalid("finite certificate without finite history"));
			}
			validate_evidence(evidence, proof_limits)?;
		}
		for evidence in &p.finite_sources {
			evidence.validate(compile, compile.nodes)?;
			for certificate in &evidence.certificates {
				validate_evidence(certificate, proof_limits)?;
			}
		}
		for specialization in &p.specializations {
			specialization.validate()?;
		}
		if p.program.regions.iter().any(|region| region.terminal_fused) {
			return Err(ArtifactError::Invalid(
				"portable artifacts cannot contain target-fused regions".into(),
			));
		}
		let typed = TypedModule::from_compiled_parts(p.source, p.program, compile)
			.map_err(LanguageError::from)?;
		let exact = p
			.exact
			.into_iter()
			.map(|(i, a)| Ok((i, a.angle()?)))
			.collect::<Result<_>>()?;
		let payloads = p
			.payloads
			.into_iter()
			.map(|(i, p)| Ok((i, p.decode(limits)?)))
			.collect::<Result<_>>()?;
		let oracles = p
			.oracles
			.into_iter()
			.map(|(i, o)| Ok((i, o.decode(limits, 0)?)))
			.collect::<Result<_>>()?;
		let mut constructed =
			Program::<Constructed>::from_template(typed, p.captures, p.sources, p.locations)
				.with_angle_captures(exact)
				.with_quantum_payloads(payloads)
				.with_oracles(oracles)?;
		constructed.state.artifact_sources = p.finite_sources;
		constructed.state.compilation_evidence = p.evidence;
		constructed.state.specializations = p.specializations;
		constructed.state.artifact_publishers = p.previous;
		constructed.state.artifact_publishers.push(p.publisher);
		let mut verified = constructed.verify()?;
		let snapshot = crate::OptimizerSnapshot::Structured(verified.ssa().snapshot());
		verified.set_provenance(crate::PortableProvenance::with_history(snapshot, p.claims));
		if verified.retained_bytes()? > compile.storage_bytes {
			return Err(ArtifactError::Budget);
		}
		Ok(verified.compile()?)
	}
	/// Historical binding/provenance data retained by a loaded artifact. These are data, not proofs.
	#[must_use]
	pub fn publication_history(&self) -> &[ssa::SnapshotId] {
		&self.state.verified.state.artifact_publishers
	}
	#[must_use]
	pub fn artifact_sources(&self) -> &[FiniteSourceEvidence] {
		&self.state.verified.state.artifact_sources
	}
}

impl Program<Executable> {
	#[must_use]
	pub fn compilation_evidence(&self) -> &[CompilationEvidence] {
		&self.state.verified.state.compilation_evidence
	}
}

fn bounded_json(value: &impl Serialize, limit: usize) -> Result<String> {
	struct Writer {
		bytes: Vec<u8>,
		limit: usize,
		exceeded: bool,
	}
	impl std::io::Write for Writer {
		fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
			let Some(length) = self
				.bytes
				.len()
				.checked_add(bytes.len())
				.filter(|n| *n <= self.limit)
			else {
				self.exceeded = true;
				return Err(std::io::Error::other("artifact byte limit"));
			};
			if length > self.bytes.capacity() {
				let capacity = self
					.bytes
					.capacity()
					.saturating_mul(2)
					.max(64)
					.max(length)
					.min(self.limit);
				self.bytes
					.try_reserve_exact(capacity.saturating_sub(self.bytes.len()))
					.map_err(|error| {
						self.exceeded = true;
						std::io::Error::other(error)
					})?;
			}
			self.bytes.extend_from_slice(bytes);
			Ok(bytes.len())
		}
		fn flush(&mut self) -> std::io::Result<()> {
			Ok(())
		}
	}
	let mut writer = Writer {
		bytes: Vec::new(),
		limit,
		exceeded: false,
	};
	if let Err(error) = serde_json::to_writer(&mut writer, value) {
		return Err(if writer.exceeded {
			ArtifactError::Budget
		} else {
			invalid(error)
		});
	}
	String::from_utf8(writer.bytes).map_err(invalid)
}

impl Publication {
	fn validate_angles(&self) -> Result<()> {
		if self
			.exact
			.values()
			.chain(self.finite_sources.iter().flat_map(|report| {
				report
					.occurrences
					.iter()
					.flat_map(|item| item.targets.iter().flatten())
			}))
			.any(|value| matches!(value, AngleData::RationalPi { .. }))
		{
			return Err(invalid("unsupported angle in compiled program"));
		}
		Ok(())
	}

	fn reconstruction_bytes(&self) -> Result<usize> {
		fn matrix(m: &MatrixData) -> Result<usize> {
			m.dimension
				.checked_mul(m.dimension)
				.and_then(|n| n.checked_mul(size_of::<num_complex::Complex64>()))
				.and_then(|n| n.checked_mul(4))
				.ok_or(ArtifactError::Budget)
		}
		fn oracle(o: &OracleData, depth: usize) -> Result<usize> {
			if depth > 64 {
				return Err(ArtifactError::Budget);
			}
			let dimension = 1usize
				.checked_shl(u32::try_from(o.qubits).map_err(|_| ArtifactError::Budget)?)
				.ok_or(ArtifactError::Budget)?;
			let mut bytes = dimension
				.checked_mul(dimension)
				.and_then(|n| n.checked_mul(64))
				.ok_or(ArtifactError::Budget)?;
			for op in &o.operations {
				let extra = match op {
					OracleOperation::Matrix { matrix: m, .. } => matrix(m)?,
					OracleOperation::Oracle { body, .. } => oracle(body, depth.saturating_add(1))?,
					_ => 0,
				};
				bytes = bytes.checked_add(extra).ok_or(ArtifactError::Budget)?;
			}
			Ok(bytes)
		}
		// The four-copy allowance alone can miss the padded Gram buffer
		// for scalar operators. Each decoded matrix stays live for the
		// following channels, but each Gram buffer is released immediately.
		let policy = crate::MatrixPolicy {
			max_bytes: usize::MAX,
		};
		let mut bytes = 0usize;
		let mut retained = 0usize;
		let mut peak = 0usize;
		for payload in self.payloads.values() {
			let (matrices, channel) = match payload {
				PayloadData::Matrix { matrix, .. } => (std::slice::from_ref(matrix), false),
				PayloadData::Channel { kraus, .. } => (kraus.as_slice(), true),
			};
			for m in matrices {
				bytes = bytes.checked_add(matrix(m)?).ok_or(ArtifactError::Budget)?;
				let padded = policy
					.check(m.dimension, 1)
					.map_err(|_| ArtifactError::Budget)?;
				retained = retained.checked_add(padded).ok_or(ArtifactError::Budget)?;
				if channel {
					peak = peak.max(retained.checked_add(padded).ok_or(ArtifactError::Budget)?);
				}
			}
		}
		for body in self.oracles.values() {
			bytes = bytes
				.checked_add(oracle(body, 0)?)
				.ok_or(ArtifactError::Budget)?;
		}
		Ok(bytes.max(peak))
	}
}
pub(in crate::structured) const EVIDENCE_BYTE_ALLOWANCE: usize = 128;

/// Conservative retained evidence storage without allocating a serialized copy.
pub(in crate::structured) fn evidence_storage(value: &impl Serialize) -> Result<usize> {
	serialized_size(value)?
		.checked_mul(EVIDENCE_BYTE_ALLOWANCE)
		.ok_or(ArtifactError::Budget)
}

fn serialized_size(value: &impl Serialize) -> Result<usize> {
	struct Counter(usize);
	impl std::io::Write for Counter {
		fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
			self.0 = self
				.0
				.checked_add(bytes.len())
				.ok_or_else(|| std::io::Error::other("artifact storage overflow"))?;
			Ok(bytes.len())
		}
		fn flush(&mut self) -> std::io::Result<()> {
			Ok(())
		}
	}
	let mut counter = Counter(0);
	serde_json::to_writer(&mut counter, value).map_err(invalid)?;
	Ok(counter.0)
}
fn oracle_export_storage(fragment: &OracleFragment, depth: usize) -> Result<usize> {
	if depth > 64 {
		return Err(ArtifactError::Budget);
	}
	let mut bytes = fragment
		.operations()
		.len()
		.checked_mul(512)
		.ok_or(ArtifactError::Budget)?;
	for op in fragment.operations() {
		let added = match op {
			Operation::Numerical { matrix, .. } => matrix.bytes(),
			Operation::Oracle { fragment, .. } => {
				oracle_export_storage(fragment, depth.saturating_add(1))?
			}
			_ => 0,
		};
		bytes = bytes.checked_add(added).ok_or(ArtifactError::Budget)?;
	}
	Ok(bytes)
}

#[cfg_attr(
	not(test),
	expect(dead_code, reason = "awaits the compiler stage switch")
)]
mod checked;
