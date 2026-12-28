//! Nodes keep their original spans and positional capture keys. Depth is
//! checked before descent in both directions, independently of list lengths.
use super::{Error, Files, Output, Reader, Result, files::span};
use crate::{
	diagnostic::ResourceKind,
	semantic::CompileLimits,
	syntax::{
		Expression, ExpressionKind as E, Iterable, Modifier, Module, Parameter, Qualifier,
		ScalarKind, Statement, StatementKind as S, Type,
	},
};
use std::cell::Cell;

// Store a block's statement fields before its nested blocks. This keeps the
// large statement match and vector allocation frames off the recursive path.
// Use the same child order for borrowed and mutably borrowed statements.
macro_rules! bodies {
	($kind:expr, $body:ident, $visit:block) => {
		match $kind {
			S::If { then_body, else_body, .. } => {
				for $body in [then_body, else_body] $visit
			}
			S::Switch { cases, default, .. } => {
				for (_, $body) in cases $visit
				let $body = default;
				$visit
			}
			S::GateDeclaration { body: $body, .. }
			| S::Subroutine { body: $body, .. }
			| S::While { body: $body, .. }
			| S::For { body: $body, .. } => $visit,
			_ => {}
		}
	};
}

#[derive(Clone, Copy)]
struct Level(usize);

impl Level {
	fn child(self, limits: CompileLimits) -> Result<Self> {
		let limit = limits.call_depth.saturating_mul(4).min(256);
		if self.0 > limit {
			return Err(Error::limit(
				ResourceKind::SyntaxNesting,
				self.0,
				limit,
				"stored syntax nesting",
			));
		}
		Ok(Self(self.0.saturating_add(1)))
	}

	fn write_expressions(self, w: &mut Output<'_>, values: &[Expression]) -> Result<()> {
		w.list(values, |w, e| self.write_expression(w, e))
	}

	fn write_expression(self, w: &mut Output<'_>, e: &Expression) -> Result<()> {
		let next = self.child(w.budget.0)?;
		w.budget.work(1)?;
		w.span(e.span)?;
		header(w, &e.kind)?;
		match &e.kind {
			E::Unary(_, v) | E::Measure(v) => next.write_expression(w, v),
			E::Binary(_, l, r) | E::Index(l, r) => {
				next.write_expression(w, l)?;
				next.write_expression(w, r)
			}
			E::Call(_, args) | E::Array(args) => next.write_expressions(w, args),
			E::Cast(ty, v) => {
				next.write_type(w, ty)?;
				next.write_expression(w, v)
			}
			_ => Ok(()),
		}
	}
}
fn header(w: &mut Output<'_>, kind: &E) -> Result<()> {
	match kind {
		E::Number(value) => {
			w.tag(0)?;
			w.string(value)
		}
		E::BitString(value) => {
			w.tag(1)?;
			w.string(value)
		}
		E::Bool(value) => {
			w.tag(2)?;
			w.flag(*value)
		}
		E::Name(value) => {
			w.tag(3)?;
			w.string(value)
		}
		E::Capture(position) => {
			w.tag(4)?;
			w.index(*position)
		}
		E::Unary(op, _) => {
			w.tag(5)?;
			w.unary(*op)
		}
		E::Binary(op, _, _) => {
			w.tag(6)?;
			w.binary(*op)
		}
		E::Index(..) => w.tag(7),
		E::Call(name, _) => {
			w.tag(8)?;
			w.string(name)
		}
		E::Cast(..) => w.tag(9),
		E::Measure(_) => w.tag(10),
		E::Array(_) => w.tag(11),
	}
}

impl Level {
	fn write_type(self, w: &mut Output<'_>, ty: &Type) -> Result<()> {
		let next = self.child(w.budget.0)?;
		w.budget.work(1)?;
		match ty {
			Type::Scalar(kind, width) => {
				w.tag(0)?;
				w.tag(match kind {
					ScalarKind::Bool => 0,
					ScalarKind::Bit => 1,
					ScalarKind::Int => 2,
					ScalarKind::Uint => 3,
					ScalarKind::Angle => 4,
					ScalarKind::Float => 5,
				})?;
				w.optional(width.as_deref(), |w, e| next.write_expression(w, e))
			}
			Type::Qubit(width) => {
				w.tag(1)?;
				w.optional(width.as_deref(), |w, e| next.write_expression(w, e))
			}
			Type::Array {
				element,
				dimensions,
				reference,
			} => {
				w.tag(2)?;
				next.write_type(w, element)?;
				next.write_expressions(w, dimensions)?;
				w.flag(*reference)
			}
		}
	}

	fn write_signature(
		self,
		w: &mut Output<'_>,
		name: &str,
		parameters: &[Parameter],
		result: Option<&Type>,
	) -> Result<()> {
		w.string(name)?;
		w.list(parameters, |w, p| {
			w.string(&p.name)?;
			self.write_type(w, &p.ty)?;
			w.flag(p.mutable)
		})?;
		w.optional(result, |w, t| self.write_type(w, t))
	}
	fn write_modifier(self, w: &mut Output<'_>, m: &Modifier) -> Result<()> {
		match m {
			Modifier::Inverse => w.tag(0),
			Modifier::Adjoint => w.tag(1),
			Modifier::Control { positive, count } => {
				w.tag(2)?;
				w.flag(*positive)?;
				w.optional(count.as_ref(), |w, e| self.write_expression(w, e))
			}
			Modifier::Power(e) => {
				w.tag(3)?;
				self.write_expression(w, e)
			}
		}
	}

	fn write_iterable(self, w: &mut Output<'_>, iterable: &Iterable) -> Result<()> {
		match iterable {
			Iterable::Range { start, step, end } => {
				w.tag(0)?;
				self.write_expression(w, start)?;
				w.optional(step.as_ref(), |w, e| self.write_expression(w, e))?;
				self.write_expression(w, end)
			}
			Iterable::Set(items) => {
				w.tag(1)?;
				self.write_expressions(w, items)
			}
			Iterable::Expression(e) => {
				w.tag(2)?;
				self.write_expression(w, e)
			}
		}
	}
	fn write_body(self, w: &mut Output<'_>, statements: &[Statement]) -> Result<()> {
		self.write_fields(w, statements)?;
		for item in statements {
			bodies!(&item.kind, child, {
				self.child(w.budget.0)?.write_body(w, child)?;
			});
		}
		Ok(())
	}

	#[expect(
		clippy::too_many_lines,
		reason = "one exhaustive statement tag table, with nested bodies handled by the caller"
	)]
	fn write_fields(self, w: &mut Output<'_>, statements: &[Statement]) -> Result<()> {
		w.list(statements, |w, item| {
			let next = self.child(w.budget.0)?;
			w.span(item.span)?;
			match &item.kind {
				S::Routine {
					name,
					parameters,
					arity,
					capture,
					capture_span,
				} => {
					w.tag(0)?;
					w.string(name)?;
					w.list(parameters, |w, p| w.string(p))?;
					next.write_expression(w, arity)?;
					w.index(*capture)?;
					w.span(*capture_span)
				}
				S::Qubit { name, size } => {
					w.tag(1)?;
					w.string(name)?;
					w.optional(size.as_ref(), |w, e| next.write_expression(w, e))
				}
				S::Declare {
					name,
					ty,
					initializer,
					qualifier,
				} => {
					w.tag(2)?;
					w.string(name)?;
					next.write_type(w, ty)?;
					w.optional(initializer.as_ref(), |w, e| next.write_expression(w, e))?;
					w.tag(match qualifier {
						Qualifier::Local => 0,
						Qualifier::Const => 1,
						Qualifier::Input => 2,
						Qualifier::Output => 3,
					})
				}
				S::Gate {
					name,
					arguments,
					operands,
					modifiers,
				} => {
					w.tag(3)?;
					w.string(name)?;
					next.write_expressions(w, arguments)?;
					next.write_expressions(w, operands)?;
					w.list(modifiers, |w, m| next.write_modifier(w, m))
				}
				S::GateDeclaration {
					name,
					parameters,
					qubits,
					..
				} => {
					w.tag(4)?;
					w.string(name)?;
					w.list(parameters, |w, p| w.string(p))?;
					w.list(qubits, |w, p| w.string(p))
				}
				S::If { condition, .. } => {
					w.tag(5)?;
					next.write_expression(w, condition)
				}
				S::Assign {
					target,
					operator,
					value,
				} => {
					w.tag(6)?;
					next.write_expression(w, target)?;
					w.optional(*operator, Output::binary)?;
					next.write_expression(w, value)
				}
				S::Switch {
					selector, cases, ..
				} => {
					w.tag(7)?;
					next.write_expression(w, selector)?;
					w.list(cases, |w, (labels, _)| next.write_expressions(w, labels))
				}
				S::ProcedureImport {
					name,
					parameters,
					result,
					capture,
				} => {
					w.tag(8)?;
					next.write_signature(w, name, parameters, result.as_ref())?;
					w.index(*capture)
				}
				S::Subroutine {
					name,
					parameters,
					result,
					..
				} => {
					w.tag(9)?;
					next.write_signature(w, name, parameters, result.as_ref())
				}
				S::Return(value) => {
					w.tag(10)?;
					w.optional(value.as_ref(), |w, e| next.write_expression(w, e))
				}
				S::Expression(e) => {
					w.tag(11)?;
					next.write_expression(w, e)
				}
				S::Finite {
					operations,
					qubits,
					bits,
				} => {
					w.tag(12)?;
					w.list(operations, super::finite::write)?;
					next.write_expressions(w, qubits)?;
					next.write_expressions(w, bits)
				}
				S::Payload { capture, operands } => {
					w.tag(13)?;
					w.index(*capture)?;
					next.write_expressions(w, operands)
				}
				S::For {
					name, ty, iterable, ..
				} => {
					w.tag(14)?;
					w.string(name)?;
					next.write_type(w, ty)?;
					next.write_iterable(w, iterable)
				}
				S::While { condition, .. } => {
					w.tag(15)?;
					next.write_expression(w, condition)
				}
				S::Break => w.tag(16),
				S::Continue => w.tag(17),
				S::End => w.tag(18),
				S::Alias { name, value } => {
					w.tag(19)?;
					w.string(name)?;
					next.write_expression(w, value)
				}
				S::Reset(target) => {
					w.tag(20)?;
					next.write_expression(w, target)
				}
				S::Barrier(values) => {
					w.tag(21)?;
					next.write_expressions(w, values)
				}
				S::Include(_) | S::Oracle { .. } => {
					Err(Error::invalid("unexpanded include or retired oracle"))
				}
			}
		})
	}
}

pub fn write_syntax(w: &mut Output<'_>, module: &Module) -> Result<()> {
	Level(0).write_body(w, &module.statements)
}

#[derive(Clone, Copy)]
pub enum Form {
	Template,
	Structured,
}

#[derive(Clone, Copy)]
struct Context<'a> {
	files: &'a Files,
	nodes: &'a Cell<usize>,
	level: Level,
	form: Form,
}

impl Context<'_> {
	fn child(self, r: &Reader<'_>) -> Result<Self> {
		self.nodes.set(self.nodes.get().saturating_add(1));
		Ok(Self {
			level: self.level.child(r.budget.0)?,
			..self
		})
	}
	fn expressions(self, r: &mut Reader<'_>) -> Result<Vec<Expression>> {
		r.list(2, |r| self.expression(r))
	}
	fn boxed(self, r: &mut Reader<'_>) -> Result<Box<Expression>> {
		r.budget.reserve(size_of::<Expression>())?;
		Ok(Box::new(self.expression(r)?))
	}
	fn expression(self, r: &mut Reader<'_>) -> Result<Expression> {
		let next = self.child(r)?;
		r.budget.work(1)?;
		let location = span(r, self.files.sources())?;
		// Keep the per-node decode frame small. Nested lists can include
		// another list, a cast or a boxed operator at every level.
		let kind = match r.tag()? {
			op @ 5..=7 => next.operator(r, op),
			8 => next.call(r),
			9 => next.cast(r),
			10 => next.boxed(r).map(E::Measure),
			11 => next.expressions(r).map(E::Array),
			tag => Self::atom(r, tag),
		}?;
		Ok(Expression {
			span: location,
			kind,
		})
	}

	fn operator(self, r: &mut Reader<'_>, op: u8) -> Result<E> {
		match op {
			5 => Ok(E::Unary(r.unary()?, self.boxed(r)?)),
			6 => Ok(E::Binary(r.binary()?, self.boxed(r)?, self.boxed(r)?)),
			_ => Ok(E::Index(self.boxed(r)?, self.boxed(r)?)),
		}
	}
	fn call(self, r: &mut Reader<'_>) -> Result<E> {
		Ok(E::Call(r.string()?, self.expressions(r)?))
	}
	fn cast(self, r: &mut Reader<'_>) -> Result<E> {
		Ok(E::Cast(self.ty(r)?, self.boxed(r)?))
	}
	fn atom(r: &mut Reader<'_>, tag: u8) -> Result<E> {
		Ok(match tag {
			0 => E::Number(r.string()?),
			1 => E::BitString(r.string()?),
			2 => E::Bool(r.flag()?),
			3 => E::Name(r.string()?),
			4 => E::Capture(r.index()?),
			_ => return Err(Error::invalid("unknown stored expression")),
		})
	}
	fn ty(self, r: &mut Reader<'_>) -> Result<Type> {
		let next = self.child(r)?;
		r.budget.work(1)?;
		Ok(match r.tag()? {
			0 => Type::Scalar(
				match r.tag()? {
					0 => ScalarKind::Bool,
					1 => ScalarKind::Bit,
					2 => ScalarKind::Int,
					3 => ScalarKind::Uint,
					4 => ScalarKind::Angle,
					5 => ScalarKind::Float,
					_ => return Err(Error::invalid("unknown stored scalar kind")),
				},
				r.optional(|r| next.boxed(r))?,
			),
			1 => Type::Qubit(r.optional(|r| next.boxed(r))?),
			2 => {
				r.budget.reserve(size_of::<Type>())?;
				Type::Array {
					element: Box::new(next.ty(r)?),
					dimensions: next.expressions(r)?,
					reference: r.flag()?,
				}
			}
			_ => return Err(Error::invalid("unknown stored type")),
		})
	}
	fn modifier(self, r: &mut Reader<'_>) -> Result<Modifier> {
		Ok(match r.tag()? {
			0 => Modifier::Inverse,
			1 => Modifier::Adjoint,
			2 => Modifier::Control {
				positive: r.flag()?,
				count: r.optional(|r| self.expression(r))?,
			},
			3 => Modifier::Power(self.expression(r)?),
			_ => return Err(Error::invalid("unknown stored modifier")),
		})
	}

	fn iterable(self, r: &mut Reader<'_>) -> Result<Iterable> {
		Ok(match r.tag()? {
			0 => Iterable::Range {
				start: self.expression(r)?,
				step: r.optional(|r| self.expression(r))?,
				end: self.expression(r)?,
			},
			1 => Iterable::Set(self.expressions(r)?),
			2 => Iterable::Expression(self.expression(r)?),
			_ => return Err(Error::invalid("unknown stored iterable")),
		})
	}
	fn body(self, r: &mut Reader<'_>) -> Result<Vec<Statement>> {
		let mut statements = self.fields(r)?;
		for item in &mut statements {
			bodies!(&mut item.kind, child, {
				*child = self.child(r)?.body(r)?;
			});
		}
		Ok(statements)
	}
	#[expect(
		clippy::too_many_lines,
		reason = "one statement tag table matching the field order of write_fields"
	)]
	fn fields(self, r: &mut Reader<'_>) -> Result<Vec<Statement>> {
		r.list(2, |r| {
			let next = self.child(r)?;
			let location = span(r, self.files.sources())?;
			let kind = match r.tag()? {
				0 => S::Routine {
					name: r.string()?,
					parameters: r.list(8, Reader::string)?,
					arity: next.expression(r)?,
					capture: r.index()?,
					capture_span: span(r, self.files.sources())?,
				},
				1 => S::Qubit {
					name: r.string()?,
					size: r.optional(|r| next.expression(r))?,
				},
				2 => S::Declare {
					name: r.string()?,
					ty: next.ty(r)?,
					initializer: r.optional(|r| next.expression(r))?,
					qualifier: match r.tag()? {
						0 => Qualifier::Local,
						1 => Qualifier::Const,
						2 => Qualifier::Input,
						3 => Qualifier::Output,
						_ => return Err(Error::invalid("unknown stored declaration qualifier")),
					},
				},
				3 => S::Gate {
					name: r.string()?,
					arguments: next.expressions(r)?,
					operands: next.expressions(r)?,
					modifiers: r.list(1, |r| next.modifier(r))?,
				},
				4 => S::GateDeclaration {
					name: r.string()?,
					parameters: r.list(8, Reader::string)?,
					qubits: r.list(8, Reader::string)?,
					body: Vec::new(),
				},
				5 => S::If {
					condition: next.expression(r)?,
					then_body: Vec::new(),
					else_body: Vec::new(),
				},
				6 => S::Assign {
					target: next.expression(r)?,
					operator: r.optional(Reader::binary)?,
					value: next.expression(r)?,
				},
				7 => S::Switch {
					selector: next.expression(r)?,
					cases: r.list(8, |r| Ok((next.expressions(r)?, Vec::new())))?,
					default: Vec::new(),
				},
				tag @ (8 | 9) => {
					if tag == 8 && matches!(self.form, Form::Template) {
						return Err(Error::invalid("procedure import in macro template"));
					}
					let name = r.string()?;
					let parameters = r.list(11, |r| {
						Ok(Parameter {
							name: r.string()?,
							ty: next.ty(r)?,
							mutable: r.flag()?,
						})
					})?;
					let result = r.optional(|r| next.ty(r))?;
					if tag == 8 {
						S::ProcedureImport {
							name,
							parameters,
							result,
							capture: r.index()?,
						}
					} else {
						S::Subroutine {
							name,
							parameters,
							result,
							body: Vec::new(),
						}
					}
				}
				10 => S::Return(r.optional(|r| next.expression(r))?),
				11 => S::Expression(next.expression(r)?),
				12 if matches!(self.form, Form::Structured) => S::Finite {
					operations: r.list(9, super::finite::read)?,
					qubits: next.expressions(r)?,
					bits: next.expressions(r)?,
				},
				13 if matches!(self.form, Form::Structured) => S::Payload {
					capture: r.index()?,
					operands: next.expressions(r)?,
				},
				14 => S::For {
					name: r.string()?,
					ty: next.ty(r)?,
					iterable: next.iterable(r)?,
					body: Vec::new(),
				},
				15 => S::While {
					condition: next.expression(r)?,
					body: Vec::new(),
				},
				16 => S::Break,
				17 => S::Continue,
				18 => S::End,
				19 => S::Alias {
					name: r.string()?,
					value: next.expression(r)?,
				},
				20 => S::Reset(next.expression(r)?),
				21 => S::Barrier(next.expressions(r)?),
				_ => {
					return Err(Error::invalid(
						"invalid stored statement for this source form",
					));
				}
			};
			Ok(Statement {
				kind,
				span: location,
			})
		})
	}
}

/// Return the live syntax bytes to carry across the outer stream's finish.
pub fn read_syntax(r: &mut Reader<'_>, files: &Files, form: Form) -> Result<(Module, usize)> {
	let before = r.budget.0.storage_bytes;
	r.budget.reserve(size_of::<Module>())?;
	let nodes = Cell::new(0);
	let statements = Context {
		files,
		nodes: &nodes,
		form,
		level: Level(0),
	}
	.body(r)?;
	// Until semantic preflight admits its own pending vector, cover the scan
	// before handing over the decoded tree. Each node or body visit allows
	// one tagged reference and a depth. Account for old and new capacities
	// during doubling, with a four-element minimum only for nonempty input.
	if nodes.get() != 0 {
		let scratch = nodes
			.get()
			.saturating_mul(3)
			.max(4)
			.checked_mul(size_of::<[usize; 3]>())
			.ok_or_else(|| Error::budget("syntax scan storage"))?;
		r.budget.check(scratch)?;
	}
	Ok((
		Module { statements },
		before.saturating_sub(r.budget.0.storage_bytes),
	))
}
