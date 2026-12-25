//! Token representations preserving literal spelling and source coordinates.
use crate::SourceSpan;

/// The token adapter preserves literal spelling and compiler/source locations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
	pub kind: TokenKind,
	pub span: Option<SourceSpan>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenKind {
	Identifier(String),
	Number(String),
	String(String),
	Symbol(String),
	Capture(usize),
}
impl TokenKind {
	#[must_use]
	pub fn spelling(&self) -> &str {
		match self {
			Self::Identifier(s) | Self::Number(s) | Self::String(s) | Self::Symbol(s) => s,
			Self::Capture(_) => "${capture}",
		}
	}
}
