//! Admit a sibling group before descending, borrowing its original storage.
//! Check all immediate children before scanning each group last to first.
//! This preserves which budget fails first. Only depth consumes stack space.
use super::{CompileLimits, SemanticError};
use crate::{
	diagnostic::ResourceKind,
	syntax::{self, Expression, ExpressionKind as E, Statement, StatementKind as S},
};

enum Group<'a> {
	Body(&'a [Statement]),
	Expressions(&'a [Expression]),
	Types(&'a [syntax::Type]),
	Parameters(&'a [syntax::Parameter]),
	Modifiers(&'a [syntax::Modifier]),
	Cases(&'a [(Vec<Expression>, Vec<Statement>)]),
}

use Group::{Body, Cases, Expressions, Modifiers, Parameters, Types};

const fn ty_group(value: &syntax::Type) -> Group<'_> {
	Types(std::slice::from_ref(value))
}

const fn expr(value: &Expression) -> Group<'_> {
	Expressions(std::slice::from_ref(value))
}

const fn factor(modifier: &syntax::Modifier) -> Option<&Expression> {
	match modifier {
		syntax::Modifier::Inverse | syntax::Modifier::Adjoint => None,
		syntax::Modifier::Control { count, .. } => count.as_ref(),
		syntax::Modifier::Power(value) => Some(value),
	}
}

struct Scan {
	nodes: usize,
	limits: CompileLimits,
}

pub(super) fn check(
	module: &syntax::Module,
	limits: CompileLimits,
) -> Result<usize, SemanticError> {
	let mut scan = Scan { nodes: 0, limits };
	scan.visit(&[Body(&module.statements)], 0)?;
	Ok(scan.nodes)
}

impl Scan {
	fn charge(&mut self, count: usize, depth: usize) -> Result<(), SemanticError> {
		if count == 0 {
			return Ok(());
		}
		// The first child consumes a node before the depth check. Admit
		// the rest at that same depth, reporting the first unfunded node.
		let nesting = self.limits.call_depth.saturating_mul(4);
		if self.nodes < self.limits.nodes && depth > nesting {
			return Err(SemanticError::limit(
				ResourceKind::SyntaxNesting,
				depth,
				nesting,
				"syntax nesting budget exceeded",
			));
		}
		self.nodes = self
			.nodes
			.checked_add(count)
			.filter(|n| *n <= self.limits.nodes)
			.ok_or_else(|| {
				SemanticError::limit(
					ResourceKind::CompileNodes,
					self.limits.nodes.saturating_add(1),
					self.limits.nodes,
					"syntax node budget exceeded",
				)
			})?;
		Ok(())
	}

	fn admit(&mut self, group: &Group<'_>, depth: usize) -> Result<(), SemanticError> {
		match group {
			Body(items) => self.charge(items.len(), depth),
			Expressions(items) => self.charge(items.len(), depth),
			Types(items) => self.charge(items.len(), depth),
			Parameters(items) => self.charge(items.len(), depth),
			Modifiers(items) => {
				for _ in items.iter().filter_map(factor) {
					self.charge(1, depth)?;
				}
				Ok(())
			}
			Cases(items) => {
				for (labels, body) in *items {
					self.charge(labels.len(), depth)?;
					self.charge(body.len(), depth)?;
				}
				Ok(())
			}
		}
	}

	fn visit(&mut self, groups: &[Group<'_>], depth: usize) -> Result<(), SemanticError> {
		for group in groups {
			self.admit(group, depth)?;
		}
		let child = depth.saturating_add(1);
		for group in groups.iter().rev() {
			match group {
				Body(items) => {
					for statement in items.iter().rev() {
						self.statement(&statement.kind, child)?;
					}
				}
				Expressions(items) => {
					for value in items.iter().rev() {
						self.expression(&value.kind, child)?;
					}
				}
				Types(items) => {
					for ty in items.iter().rev() {
						self.ty(ty, child)?;
					}
				}
				Parameters(items) => {
					for parameter in items.iter().rev() {
						self.ty(&parameter.ty, child)?;
					}
				}
				Modifiers(items) => {
					for value in items.iter().rev().filter_map(factor) {
						self.expression(&value.kind, child)?;
					}
				}
				Cases(items) => {
					for (labels, body) in items.iter().rev() {
						for statement in body.iter().rev() {
							self.statement(&statement.kind, child)?;
						}
						for value in labels.iter().rev() {
							self.expression(&value.kind, child)?;
						}
					}
				}
			}
		}
		Ok(())
	}

	fn statement(&mut self, statement: &S, depth: usize) -> Result<(), SemanticError> {
		match statement {
			S::Finite {
				operations,
				qubits,
				bits,
			} => {
				if operations.len() > self.limits.nodes {
					return Err(SemanticError::budget("finite fragment operations"));
				}
				for operation in operations {
					operation.check_depth(self.limits.call_depth.min(256))?;
				}
				self.visit(&[Expressions(qubits), Expressions(bits)], depth)
			}
			S::Oracle { arity, .. } | S::Routine { arity, .. } => self.visit(&[expr(arity)], depth),
			S::Qubit { size, .. } | S::Return(size) => {
				self.visit(&[Expressions(size.as_slice())], depth)
			}
			S::Declare {
				ty, initializer, ..
			} => self.visit(&[ty_group(ty), Expressions(initializer.as_slice())], depth),
			S::Alias { value, .. } | S::Reset(value) | S::Expression(value) => {
				self.visit(&[expr(value)], depth)
			}
			S::Assign { target, value, .. } => self.visit(&[expr(target), expr(value)], depth),
			S::Gate {
				arguments,
				operands,
				modifiers,
				..
			} => self.visit(
				&[
					Expressions(arguments),
					Expressions(operands),
					Modifiers(modifiers),
				],
				depth,
			),
			S::GateDeclaration { body, .. } => self.visit(&[Body(body)], depth),
			S::ProcedureImport {
				parameters, result, ..
			}
			| S::Subroutine {
				parameters, result, ..
			} => {
				let body = if let S::Subroutine { body, .. } = statement {
					body.as_slice()
				} else {
					&[]
				};
				self.visit(
					&[Parameters(parameters), Types(result.as_slice()), Body(body)],
					depth,
				)
			}
			S::Barrier(values)
			| S::Payload {
				operands: values, ..
			} => self.visit(&[Expressions(values)], depth),
			S::Include(_) | S::Break | S::Continue | S::End => Ok(()),
			S::If {
				condition,
				then_body,
				else_body,
			} => self.visit(&[expr(condition), Body(then_body), Body(else_body)], depth),
			S::While { condition, body } => self.visit(&[expr(condition), Body(body)], depth),
			S::Switch {
				selector,
				cases,
				default,
			} => self.visit(&[expr(selector), Cases(cases), Body(default)], depth),
			S::For {
				ty, iterable, body, ..
			} => match iterable {
				syntax::Iterable::Range { start, step, end } => self.visit(
					&[
						ty_group(ty),
						expr(start),
						Expressions(step.as_slice()),
						expr(end),
						Body(body),
					],
					depth,
				),
				syntax::Iterable::Set(values) => {
					self.visit(&[ty_group(ty), Expressions(values), Body(body)], depth)
				}
				syntax::Iterable::Expression(value) => {
					self.visit(&[ty_group(ty), expr(value), Body(body)], depth)
				}
			},
		}
	}

	fn expression(&mut self, value: &E, depth: usize) -> Result<(), SemanticError> {
		match value {
			E::Unary(_, value) | E::Measure(value) => self.visit(&[expr(value)], depth),
			E::Binary(_, left, right) | E::Index(left, right) => {
				self.visit(&[expr(left), expr(right)], depth)
			}
			E::Call(_, arguments) | E::Array(arguments) => {
				self.visit(&[Expressions(arguments)], depth)
			}
			E::Cast(ty, value) => self.visit(&[ty_group(ty), expr(value)], depth),
			E::Name(_) | E::Number(_) | E::BitString(_) | E::Bool(_) | E::Capture(_) => Ok(()),
		}
	}

	fn ty(&mut self, ty: &syntax::Type, depth: usize) -> Result<(), SemanticError> {
		match ty {
			syntax::Type::Scalar(_, width) | syntax::Type::Qubit(width) => width
				.as_ref()
				.map_or(Ok(()), |value| self.visit(&[expr(value)], depth)),
			syntax::Type::Array {
				element,
				dimensions,
				..
			} => self.visit(&[ty_group(element), Expressions(dimensions)], depth),
		}
	}
}
