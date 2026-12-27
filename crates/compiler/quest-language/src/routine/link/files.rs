//! Associate imported spans with the source publication that issued them.
//! Keep text and coordinates, without retaining the original execution graph.
use super::{Arc, Lineage, Plan, SourceId, Sources};
#[cfg(feature = "templates")]
use super::{CompileLimits, Linked, Result, SemanticError, SnapshotId, sum};
#[cfg(feature = "templates")]
use crate::SourceMap;

#[cfg(feature = "templates")]
/// Compiler coordinates retained when the enclosing Rust source text is unavailable.
#[derive(Debug, Clone)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct MacroLocation {
	pub span: crate::SourceSpan,
	pub file: String,
	pub line: usize,
	pub column: usize,
}
#[cfg(feature = "templates")]
impl MacroLocation {
	#[doc(hidden)]
	#[must_use]
	pub fn attach(mut diagnostic: crate::Diagnostic, locations: &[Self]) -> crate::Diagnostic {
		if diagnostic.labels.is_empty()
			&& let Some(span) = diagnostic.occurrence
		{
			if diagnostic.sources.slice(span).is_ok() {
				diagnostic.labels.push(crate::diagnostic::Label {
					span,
					style: crate::diagnostic::LabelStyle::Primary,
					message: diagnostic.message.clone(),
				});
			} else if let Some(location) = locations.iter().find(|location| location.span == span) {
				diagnostic.notes.push(format!(
					"Rust source location: {}:{}:{}",
					location.file, location.line, location.column
				));
			}
		}
		diagnostic
	}
}

/// Immutable diagnostics for one caller, shared across template invocations.
#[derive(Debug)]
pub struct Files {
	#[cfg(feature = "templates")]
	sources: SourceMap,
	#[cfg(feature = "templates")]
	locations: Vec<MacroLocation>,
	#[cfg(feature = "templates")]
	reserved: Vec<SourceId>,
	bytes: usize,
}

impl Files {
	#[must_use]
	pub const fn retained_bytes(&self) -> usize {
		self.bytes
	}
}

#[cfg(feature = "templates")]
impl Files {
	/// Reserve the original text, coordinates and identity index before linkage.
	/// # Errors
	/// Rejects exhausted storage or work limits.
	pub fn new(
		sources: SourceMap,
		locations: Vec<MacroLocation>,
		mut limits: CompileLimits,
	) -> Result<(Arc<Self>, CompileLimits)> {
		let ids = sources
			.iter()
			.map(crate::SourceSnapshot::id)
			.chain(locations.iter().map(|loc| loc.span.source()));
		let count = sum([sources.iter().count(), locations.len()])?;
		limits.nodes = limits
			.nodes
			.checked_sub(count)
			.ok_or_else(|| SemanticError::budget("source positions"))?;
		let bytes = sources.iter().try_fold(0, |total, source| {
			// One tree node, the Arc headers and both UTF-8 allocations.
			sum([total, source.name().len(), source.text().len(), 1024])
		})?;
		let bytes = locations
			.iter()
			.try_fold(bytes, |total, loc| sum([total, loc.file.capacity()]))?;
		let bytes = sum([
			bytes,
			size_of::<Self>(),
			size_of::<[usize; 2]>(),
			super::super::bytes::<MacroLocation>(locations.capacity())?,
			super::super::bytes::<SourceId>(count)?,
		])?;
		// The caller retains a checked publication, syntax Arc and origin index.
		let overhead = sum([bytes, size_of::<Linked>(), size_of::<Lineage>(), 1024])?;
		limits.storage_bytes = limits
			.storage_bytes
			.checked_sub(overhead)
			.ok_or_else(|| SemanticError::budget("source storage"))?;
		let mut reserved = Vec::new();
		reserved
			.try_reserve_exact(count)
			.map_err(|_| SemanticError::budget("source identities"))?;
		reserved.extend(ids);
		reserved.sort_unstable();
		reserved.dedup();
		Ok((
			Arc::new(Self {
				sources,
				locations,
				reserved,
				bytes,
			}),
			limits,
		))
	}

	#[must_use]
	pub const fn sources(&self) -> &SourceMap {
		&self.sources
	}

	#[must_use]
	pub fn locations(&self) -> &[MacroLocation] {
		&self.locations
	}

	pub(crate) fn reserved(&self) -> &[SourceId] {
		&self.reserved
	}
}

#[cfg(feature = "templates")]
impl Linked {
	/// Called on a fresh link before extracting any handles.
	pub(crate) fn with_files(mut self, files: Arc<Files>) -> Self {
		if !files.reserved.is_empty() {
			let lineage = self.lineage.get_or_insert_with(Arc::default);
			Arc::make_mut(lineage)
				.files
				.insert(self.verified.snapshot(), files);
		}
		self
	}

	pub(crate) fn files(&self, snapshot: SnapshotId) -> Option<&Files> {
		Some(self.lineage.as_ref()?.files.get(&snapshot)?)
	}
}

impl Lineage {
	pub(super) fn retain_imported_files(&mut self, plan: &Plan<'_>, origins: &Sources) {
		// Reuse the linker's ordered index while both namespaces are still live.
		for source in &plan.sources {
			if let Some(lineage) = source.lineage {
				for (snapshot, files) in &lineage.files {
					let owner = Some(*snapshot);
					let range = (owner, SourceId::new(0))..=(owner, SourceId::new(u64::MAX));
					if origins.range(range).next().is_some() {
						self.files
							.entry(*snapshot)
							.or_insert_with(|| Arc::clone(files));
					}
				}
			}
		}
	}
}
