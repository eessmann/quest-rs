//! Compiler-owned failures preserve concrete stage and candidate error types.
mod compiler;
mod language;

pub use compiler::CompilerError;
pub use language::LanguageError;
#[expect(
	clippy::redundant_pub_crate,
	reason = "Internal helper shared only with lowered stage diagnostics"
)]
pub(crate) use language::language_failure;
