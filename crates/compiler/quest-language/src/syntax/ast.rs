//! Structured AST nodes retained after admission as the canonical export authority.
use crate::SourceSpan;

/// Structured syntax remains available after admission for canonical export.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Module {
	pub statements: Vec<Statement>,
}
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Statement {
	pub kind: StatementKind,
	pub span: Option<SourceSpan>,
}
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum StatementKind {
	Include(String),
	/// Rust payload identity and checked local arity; no captured data lives here.
	Oracle {
		name: String,
		arity: Expression,
		capture: usize,
	},
	Alias {
		name: String,
		value: Expression,
	},
	Qubit {
		name: String,
		size: Option<Expression>,
	},
	Declare {
		name: String,
		ty: Type,
		initializer: Option<Expression>,
		qualifier: Qualifier,
	},
	Assign {
		target: Expression,
		operator: Option<BinaryOperator>,
		value: Expression,
	},
	Gate {
		name: String,
		arguments: Vec<Expression>,
		operands: Vec<Expression>,
		modifiers: Vec<Modifier>,
	},
	GateDeclaration {
		name: String,
		parameters: Vec<String>,
		qubits: Vec<String>,
		body: Vec<Statement>,
	},
	Subroutine {
		name: String,
		parameters: Vec<Parameter>,
		result: Option<Type>,
		body: Vec<Statement>,
	},
	If {
		condition: Expression,
		then_body: Vec<Statement>,
		else_body: Vec<Statement>,
	},
	Switch {
		selector: Expression,
		cases: Vec<(Vec<Expression>, Vec<Statement>)>,
		default: Vec<Statement>,
	},
	For {
		name: String,
		ty: Type,
		iterable: Iterable,
		body: Vec<Statement>,
	},
	While {
		condition: Expression,
		body: Vec<Statement>,
	},
	/// Immutable channel bank identity; constructed by typed frontends, never inferred from QASM.
	Payload {
		capture: usize,
		operands: Vec<Expression>,
	},
	/// Checked finite semantic operations with lexical operand mappings.
	Finite {
		operations: Vec<crate::semantic::finite::FiniteOperation>,
		qubits: Vec<Expression>,
		bits: Vec<Expression>,
	},
	Reset(Expression),
	Barrier(Vec<Expression>),
	Expression(Expression),
	Return(Option<Expression>),
	Break,
	Continue,
	End,
	/// Structured-only external procedure. Its checked handle supplies the body.
	#[cfg_attr(feature = "serde", serde(skip))]
	ProcedureImport {
		name: String,
		parameters: Vec<Parameter>,
		result: Option<Type>,
		capture: usize,
	},
	/// A Rust handle at this capture position must supply the declared interface.
	#[cfg_attr(feature = "serde", serde(skip))]
	Routine {
		name: String,
		parameters: Vec<String>,
		arity: Expression,
		capture: usize,
		capture_span: Option<SourceSpan>,
	},
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Qualifier {
	Local,
	Const,
	Input,
	Output,
}
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Parameter {
	pub name: String,
	pub ty: Type,
	pub mutable: bool,
}
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Type {
	Scalar(ScalarKind, Option<Box<Expression>>),
	Qubit(Option<Box<Expression>>),
	Array {
		element: Box<Self>,
		dimensions: Vec<Expression>,
		reference: bool,
	},
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum ScalarKind {
	Bool,
	Bit,
	Int,
	Uint,
	Angle,
	Float,
}
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Iterable {
	Range {
		start: Expression,
		step: Option<Expression>,
		end: Expression,
	},
	Set(Vec<Expression>),
	Expression(Expression),
}
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Modifier {
	Inverse,
	Adjoint,
	Control {
		positive: bool,
		count: Option<Expression>,
	},
	Power(Expression),
}
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Expression {
	pub kind: ExpressionKind,
	pub span: Option<SourceSpan>,
}
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum ExpressionKind {
	Number(String),
	BitString(String),
	Bool(bool),
	Name(String),
	Capture(usize),
	Unary(UnaryOperator, Box<Expression>),
	Binary(BinaryOperator, Box<Expression>, Box<Expression>),
	Index(Box<Expression>, Box<Expression>),
	Call(String, Vec<Expression>),
	Cast(Type, Box<Expression>),
	Measure(Box<Expression>),
	Array(Vec<Expression>),
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum UnaryOperator {
	Negate,
	Not,
	Complement,
	Positive,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum BinaryOperator {
	Add,
	Subtract,
	Multiply,
	Divide,
	Remainder,
	Power,
	ShiftLeft,
	ShiftRight,
	BitAnd,
	BitOr,
	BitXor,
	And,
	Or,
	Equal,
	NotEqual,
	Less,
	LessEqual,
	Greater,
	GreaterEqual,
}
