//! Diagnostic labels, provenance traces, execution context, and fix suggestions.
use crate::SourceSpan;

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Entity {
	Symbol(String),
	Gate(String),
	Function(String),
	Value(IrOccurrence),
	Block(IrOccurrence),
	Operation(InstructionOccurrence),
	Include(String),
}
/// Stable identity for an SSA object, including the program that owns it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct IrOccurrence {
	pub program: u64,
	pub index: usize,
}
/// A block-local instruction occurrence with its complete owning identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct InstructionOccurrence {
	pub program: u64,
	pub block: usize,
	pub instruction: usize,
}
/// A typed interpreter call-stack entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ExecutionContext {
	pub region: IrOccurrence,
	pub block: IrOccurrence,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum LabelStyle {
	Primary,
	Secondary,
}
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Label {
	pub span: SourceSpan,
	pub style: LabelStyle,
	pub message: String,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum TraceKind {
	Definition,
	Call,
	Include,
}
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TraceFrame {
	pub kind: TraceKind,
	pub span: SourceSpan,
	pub message: String,
}
#[derive(Debug, Default, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Provenance {
	pub entity: Option<Entity>,
	pub trace: Vec<TraceFrame>,
	pub execution: Vec<ExecutionContext>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Suggestion {
	pub message: String,
	pub replacement: Option<Replacement>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Replacement {
	pub span: SourceSpan,
	pub text: String,
}
