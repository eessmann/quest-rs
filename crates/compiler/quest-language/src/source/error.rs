//! Errors returned when constructing or resolving source identities and spans.

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum SourceError {
	#[error("source range is reversed")]
	ReversedRange,
	#[error("source range exceeds the snapshot")]
	OutOfBounds,
	#[error("source range splits a UTF-8 character")]
	NotCharBoundary,
	#[error("span belongs to a different source")]
	WrongSource,
	#[error("source identity is absent from the source map")]
	UnknownSource,
	#[error("source identity already exists")]
	DuplicateIdentity,
}
