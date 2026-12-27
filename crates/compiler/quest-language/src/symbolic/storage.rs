//! Original source obligations for portable storage.
pub use super::source::{Kind, Source};
impl super::Expr {
	pub(crate) fn source(&self) -> &Source {
		&self.source
	}
}
