//! Immutable source map indexed by unique `SourceId`.
use super::{SourceError, SourceId, SourceSnapshot, SourceSpan};
use std::collections::BTreeMap;

/// Immutable entries indexed by identity. Reusing an identity is rejected.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(
	feature = "serde",
	serde(try_from = "Vec<SourceSnapshot>", into = "Vec<SourceSnapshot>")
)]
pub struct SourceMap {
	sources: BTreeMap<SourceId, SourceSnapshot>,
}
impl SourceMap {
	/// Add an owned immutable snapshot.
	///
	/// # Errors
	/// Returns `DuplicateIdentity` without replacing an existing entry.
	pub fn insert(&mut self, source: SourceSnapshot) -> Result<(), SourceError> {
		match self.sources.entry(source.id()) {
			std::collections::btree_map::Entry::Vacant(entry) => {
				entry.insert(source);
				Ok(())
			}
			std::collections::btree_map::Entry::Occupied(_) => Err(SourceError::DuplicateIdentity),
		}
	}
	#[must_use]
	pub fn get(&self, id: SourceId) -> Option<&SourceSnapshot> {
		self.sources.get(&id)
	}
	pub fn iter(&self) -> impl Iterator<Item = &SourceSnapshot> {
		self.sources.values()
	}
	/// Resolve a span against the source collection.
	///
	/// # Errors
	/// Rejects unknown sources and invalid ranges.
	pub fn slice(&self, span: SourceSpan) -> Result<&str, SourceError> {
		self.get(span.source())
			.ok_or(SourceError::UnknownSource)?
			.slice(span)
	}
}
impl TryFrom<Vec<SourceSnapshot>> for SourceMap {
	type Error = SourceError;
	fn try_from(sources: Vec<SourceSnapshot>) -> Result<Self, Self::Error> {
		let mut map = Self::default();
		for source in sources {
			map.insert(source)?;
		}
		Ok(map)
	}
}
impl From<SourceMap> for Vec<SourceSnapshot> {
	fn from(map: SourceMap) -> Self {
		map.sources.into_values().collect()
	}
}
