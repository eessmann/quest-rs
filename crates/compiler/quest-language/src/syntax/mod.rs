//! Shared spanned syntax for the text and Rust-token frontends.

mod ast;
mod error;
mod lexer;
mod parser;
mod token;

pub use ast::{
	BinaryOperator, Expression, ExpressionKind, Iterable, Modifier, Module, Parameter, Qualifier,
	ScalarKind, Statement, StatementKind, Type, UnaryOperator,
};
pub use error::{ParseError, ParseErrorKind, ParseLimits};
pub use lexer::lex;
pub use parser::{parse_source, parse_tokens};
pub use token::{Token, TokenKind};
