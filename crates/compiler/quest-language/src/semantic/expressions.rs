use super::{
	ErrorKind, SemanticError,
	compile::{Binding, Compiler},
};
use crate::semantic::draft;
use crate::semantic::draft::InstructionKind as K;
use crate::{
	classical::{FloatWidth, ScalarType, ScalarValue, Width},
	ssa::{self, Type, ValueId},
	syntax::{self, BinaryOperator as B, Expression, ExpressionKind as E},
};

impl Compiler {
	pub fn expr(&mut self, expression: &Expression) -> Result<ValueId, SemanticError> {
		self.budget()?;
		if self.depth >= self.limits.call_depth.saturating_mul(4) {
			return Err(SemanticError::limit(
				crate::diagnostic::ResourceKind::SyntaxNesting,
				self.depth.saturating_add(1),
				self.limits.call_depth.saturating_mul(4),
				"expression nesting limit exceeded",
			));
		}
		self.depth = self
			.depth
			.checked_add(1)
			.ok_or_else(|| SemanticError::budget("expression depth overflow"))?;
		let result = self.expression_inner(expression);
		self.depth = self.depth.saturating_sub(1);
		result.map_err(|error| error.at(expression.span))
	}
	// Keep node emission and its temporaries outside the recursive dispatch frame.
	fn expression_inner(&mut self, expression: &Expression) -> Result<ValueId, SemanticError> {
		let span = expression.span;
		match &expression.kind {
			E::Unary(operator, value) => self.unary(*operator, value, span),
			E::Binary(operator @ (B::And | B::Or), left, right) => {
				self.short_circuit(*operator, left, right, span)
			}
			E::Binary(operator, left, right) => {
				self.binary_expression(*operator, left, right, span)
			}
			E::Index(_, _) if self.is_place(expression) => self.load(expression),
			E::Index(value, index) => self.index(value, index, span),
			E::Call(name, arguments) => self
				.call(name, arguments, Vec::new(), Vec::new(), span)
				.and_then(|value| {
					value.ok_or_else(|| {
						SemanticError::new(ErrorKind::Type, "void subroutine used as expression")
					})
				}),
			E::Cast(ty, value) => self.cast(ty, value, span),
			E::Measure(value) => self.measure_expression(value, span),
			E::Array(values) => self.array(values, span),
			E::Name(name) => self.name_expression(name, expression),
			E::Number(_) | E::BitString(_) | E::Bool(_) => self.constant_expression(expression),
			E::Capture(index) => self.capture_expression(*index, span),
		}
	}
	fn constant_expression(&mut self, expression: &Expression) -> Result<ValueId, SemanticError> {
		let value = self.const_eval(expression)?;
		self.emit_one(
			K::Constant(value),
			Type::Scalar(value.ty()),
			expression.span,
		)
	}
	fn capture_expression(
		&mut self,
		index: usize,
		span: Option<crate::SourceSpan>,
	) -> Result<ValueId, SemanticError> {
		let ty = Type::Scalar(ScalarType::Float(FloatWidth::F64));
		self.emit_one(
			K::Capture {
				index,
				ty: ty.clone(),
			},
			ty,
			span,
		)
	}
	fn unary(
		&mut self,
		operator: syntax::UnaryOperator,
		value: &Expression,
		span: Option<crate::SourceSpan>,
	) -> Result<ValueId, SemanticError> {
		let value = self.expr(value)?;
		let Type::Scalar(ty) = self.ty(value)? else {
			return Err(SemanticError::new(
				ErrorKind::Type,
				"unary operand must be scalar",
			));
		};
		let result = ty.unary_result(operator).map_err(SemanticError::from)?;
		self.emit_one(K::Unary { operator, value }, Type::Scalar(result), span)
	}
	fn binary_expression(
		&mut self,
		operator: syntax::BinaryOperator,
		left: &Expression,
		right: &Expression,
		span: Option<crate::SourceSpan>,
	) -> Result<ValueId, SemanticError> {
		let left = self.expr(left)?;
		let right = self.expr(right)?;
		let ty = super::binary_type(operator, self.ty(left)?, self.ty(right)?)?;
		self.emit_one(
			K::Binary {
				operator,
				left,
				right,
			},
			ty,
			span,
		)
	}
	fn load(&mut self, expression: &Expression) -> Result<ValueId, SemanticError> {
		let binding = self.place(expression)?;
		self.emit_one(
			K::Load {
				place: binding.place,
				memory: self.memory,
			},
			binding.ty,
			expression.span,
		)
	}
	fn index(
		&mut self,
		value: &Expression,
		index: &Expression,
		span: Option<crate::SourceSpan>,
	) -> Result<ValueId, SemanticError> {
		let value = self.expr(value)?;
		let index = self.expr(index)?;
		let ty = self
			.ty(value)?
			.indexed()
			.ok_or_else(|| SemanticError::new(ErrorKind::Type, "value is not indexable"))?;
		self.emit_one(K::Index { value, index }, ty, span)
	}
	fn cast(
		&mut self,
		ty: &syntax::Type,
		value: &Expression,
		span: Option<crate::SourceSpan>,
	) -> Result<ValueId, SemanticError> {
		let Type::Scalar(ty) = self.resolve_type(ty)? else {
			return Err(SemanticError::new(
				ErrorKind::Type,
				"cast target must be scalar",
			));
		};
		let value = self.expr(value)?;
		if !matches!(self.ty(value)?, Type::Scalar(source) if source.can_explicitly_cast_to(ty)) {
			return Err(SemanticError::new(
				ErrorKind::Type,
				"explicit cast is not defined for these scalar categories or widths",
			));
		}
		self.emit_one(K::Cast { value, ty }, Type::Scalar(ty), span)
	}
	fn name_expression(
		&mut self,
		name: &str,
		expression: &Expression,
	) -> Result<ValueId, SemanticError> {
		let span = expression.span;

		if matches!(name, "pi" | "π" | "tau" | "τ" | "euler" | "ℇ") {
			return self.constant_expression(expression);
		}
		let binding = self.binding(name)?;
		if let Some(value) = binding.constant {
			self.emit_one(K::Constant(value), Type::Scalar(value.ty()), span)
		} else {
			self.emit_one(
				K::Load {
					place: binding.place,
					memory: self.memory,
				},
				binding.ty,
				span,
			)
		}
	}
	fn measure_expression(
		&mut self,
		value: &Expression,
		span: Option<crate::SourceSpan>,
	) -> Result<ValueId, SemanticError> {
		let binding = self.place(value)?;
		let Type::Qubit(size) = binding.ty else {
			return Err(SemanticError::new(
				ErrorKind::Type,
				"measurement requires quantum operand",
			));
		};
		let width = Width::new(
			u8::try_from(size)
				.map_err(|_| SemanticError::new(ErrorKind::Type, "measurement exceeds 64 bits"))?,
		)
		.map_err(SemanticError::from)?;
		self.emit(
			K::Measure {
				place: binding.place,
				memory: self.memory,
			},
			vec![Type::Scalar(ScalarType::Bit(width)), Type::Memory],
			span,
		)?
		.first()
		.copied()
		.ok_or_else(|| SemanticError::invalid("missing measurement result"))
	}
	fn array(
		&mut self,
		expressions: &[Expression],
		span: Option<crate::SourceSpan>,
	) -> Result<ValueId, SemanticError> {
		let mut values = expressions
			.iter()
			.map(|expression| self.expr(expression))
			.collect::<Result<Vec<_>, _>>()?;
		let first = values
			.first()
			.copied()
			.ok_or_else(|| SemanticError::new(ErrorKind::Type, "empty array literal"))?;
		let element = self.ty(first)?.clone();
		for value in &mut values {
			*value = self.coerce(*value, &element, span)?;
		}
		let (element, dimensions) = match element {
			Type::Scalar(element) => (element, vec![values.len()]),
			Type::Array {
				element,
				dimensions,
			} => {
				let mut shape = vec![values.len()];
				shape.extend(dimensions);
				(element, shape)
			}
			_ => {
				return Err(SemanticError::new(
					ErrorKind::Type,
					"array elements must be classical",
				));
			}
		};
		self.emit_one(
			K::Array { values },
			Type::Array {
				element,
				dimensions,
			},
			span,
		)
	}
	pub fn expr_as(
		&mut self,
		expression: &Expression,
		ty: &Type,
	) -> Result<ValueId, SemanticError> {
		if let (E::Array(elements), Type::Array { dimensions, .. }) = (&expression.kind, ty) {
			self.array_as(elements, dimensions, ty, expression.span)
		} else {
			let value = self.expr(expression)?;
			self.coerce(value, ty, expression.span)
		}
	}
	fn array_as(
		&mut self,
		elements: &[Expression],
		dimensions: &[usize],
		ty: &Type,
		span: Option<crate::SourceSpan>,
	) -> Result<ValueId, SemanticError> {
		if dimensions.first().copied() != Some(elements.len()) {
			return Err(SemanticError::new(
				ErrorKind::Type,
				"array literal shape mismatch",
			));
		}
		let element_type = ty.indexed().ok_or_else(|| {
			SemanticError::new(ErrorKind::Type, "array literal requires element type")
		})?;
		let values = elements
			.iter()
			.map(|element| self.expr_as(element, &element_type))
			.collect::<Result<Vec<_>, _>>()?;
		self.emit_one(K::Array { values }, ty.clone(), span)
	}
	pub fn require_constant(&self, expression: &Expression) -> Result<(), SemanticError> {
		if let E::Array(elements) = &expression.kind {
			for element in elements {
				self.require_constant(element)?;
			}
		} else {
			self.const_eval(expression)?;
		}
		Ok(())
	}
	pub fn coerce(
		&mut self,
		value: ValueId,
		ty: &Type,
		span: Option<crate::SourceSpan>,
	) -> Result<ValueId, SemanticError> {
		if self.ty(value)? == ty {
			return Ok(value);
		}
		if let (Type::Scalar(source), Type::Scalar(target)) = (self.ty(value)?, ty) {
			if !source.can_implicitly_cast_to(*target) {
				return Err(SemanticError::new(
					ErrorKind::Type,
					"this scalar conversion requires an explicit cast",
				));
			}
			if let Some(constant) = self.constants.get(&value) {
				let converted = constant.cast(*target).map_err(SemanticError::from)?;
				return self.emit_one(K::Constant(converted), ty.clone(), span);
			}
			return self.emit_one(K::Cast { value, ty: *target }, ty.clone(), span);
		}
		Err(SemanticError::new(
			ErrorKind::Type,
			"incompatible assignment or argument type",
		))
	}
	pub fn is_place(&self, expression: &Expression) -> bool {
		match &expression.kind {
			E::Name(name) => self.binding(name).is_ok(),
			E::Index(value, _) => self.is_place(value),
			_ => false,
		}
	}
	pub fn place(&mut self, expression: &Expression) -> Result<Binding, SemanticError> {
		match &expression.kind {
			E::Name(name) => self.binding(name),
			E::Index(value, index) => {
				let mut binding = self.place(value)?;
				let id = self.expr(index)?;
				if !matches!(
					self.ty(id)?,
					Type::Scalar(ScalarType::Int(_) | ScalarType::Uint(_) | ScalarType::Bit(_))
				) {
					return Err(SemanticError::new(ErrorKind::Type, "index must be integer"));
				}
				if let Some(constant) = self.constants.get(&id) {
					let length = match &binding.ty {
						Type::Qubit(count) => Some(*count),
						Type::Array { dimensions, .. } => dimensions.first().copied(),
						Type::Scalar(ScalarType::Bit(width)) => Some(usize::from(width.value())),
						_ => None,
					};
					if let Some(length) = length {
						constant.to_index(length).map_err(SemanticError::from)?;
					}
				}
				binding.ty = binding.ty.indexed().ok_or_else(|| {
					SemanticError::new(ErrorKind::Type, "storage is not indexable")
				})?;
				binding.place.indices.push(id);
				binding.constant = None;
				Ok(binding)
			}
			_ => Err(SemanticError::new(
				ErrorKind::Type,
				"assignable reference required",
			)),
		}
	}
	pub fn call(
		&mut self,
		name: &str,
		arguments: &[Expression],
		controls: Vec<ssa::Place>,
		modifiers: Vec<ssa::GateModifier>,
		span: Option<crate::SourceSpan>,
	) -> Result<Option<ValueId>, SemanticError> {
		let Some(function) = self.functions.get(name) else {
			return self.builtin(name, arguments, span).map(Some);
		};
		let id = function.region;
		let region = self
			.program
			.regions
			.get(id.index())
			.cloned()
			.ok_or_else(|| SemanticError::invalid("missing callee region"))?;
		if arguments.len() != region.parameters.len() {
			return Err(SemanticError::new(
				ErrorKind::Type,
				"subroutine argument count mismatch",
			));
		}
		let mut actual = Vec::new();
		for (argument, parameter) in arguments.iter().zip(&region.parameters) {
			let slot = self
				.program
				.slots
				.get(parameter.index())
				.cloned()
				.ok_or_else(|| SemanticError::invalid("missing parameter slot"))?;
			let value = if slot.reference {
				self.reference_argument(argument, &slot, region.gate)?
			} else if region.gate {
				draft::CallArgument::Value(self.gate_parameter(argument)?)
			} else {
				draft::CallArgument::Value(self.expr_as(argument, &slot.ty)?)
			};
			actual.push(value);
		}
		self.emit_call(id, region.result, actual, controls, modifiers, span)
	}
	fn emit_call(
		&mut self,
		id: ssa::RegionId,
		result: Type,
		actual: Vec<draft::CallArgument>,
		controls: Vec<ssa::Place>,
		modifiers: Vec<ssa::GateModifier>,
		span: Option<crate::SourceSpan>,
	) -> Result<Option<ValueId>, SemanticError> {
		let mut results = Vec::new();
		if result != Type::Void {
			results.push(result);
		}
		results.push(Type::Memory);
		let values = self.emit(
			K::Call {
				region: id,
				repeat: crate::ssa::RepeatCount::ONE,
				arguments: actual,
				controls,
				modifiers,
				memory: self.memory,
			},
			results,
			span,
		)?;
		Ok(if values.len() > 1 {
			values.first().copied()
		} else {
			None
		})
	}
	fn reference_argument(
		&mut self,
		argument: &Expression,
		slot: &ssa::Slot,
		gate: bool,
	) -> Result<draft::CallArgument, SemanticError> {
		let binding = self.place(argument)?;
		let compatible = binding.ty == slot.ty
			|| (gate
				&& matches!((&slot.ty, &binding.ty), (Type::Qubit(1), Type::Qubit(count)) if *count > 0));
		if !compatible
			|| (slot.mutable && !binding.mutable && !matches!(binding.ty, Type::Qubit(_)))
		{
			return Err(SemanticError::new(
				ErrorKind::Alias,
				"reference type or mutability mismatch",
			));
		}
		Ok(draft::CallArgument::Reference {
			place: binding.place,
			mutable: slot.mutable,
		})
	}
	fn gate_parameter(&mut self, argument: &Expression) -> Result<ValueId, SemanticError> {
		let value = self.expr(argument)?;
		if !matches!(
			self.ty(value)?,
			Type::Scalar(
				ScalarType::Bool
					| ScalarType::Int(_)
					| ScalarType::Uint(_)
					| ScalarType::Angle(_)
					| ScalarType::Float(_)
			)
		) {
			return Err(SemanticError::new(
				ErrorKind::Type,
				"gate parameters require real scalar values",
			));
		}
		let ty = ScalarType::Float(FloatWidth::F64);
		if self.ty(value)? == &Type::Scalar(ty) {
			Ok(value)
		} else {
			self.emit_one(K::GateParameter { value }, Type::Scalar(ty), argument.span)
		}
	}
	fn builtin(
		&mut self,
		name: &str,
		arguments: &[Expression],
		span: Option<crate::SourceSpan>,
	) -> Result<ValueId, SemanticError> {
		let mut values = Vec::new();
		for argument in arguments {
			values.push(self.expr(argument)?);
		}
		self.emit_builtin(name, values, span)
	}
	fn emit_builtin(
		&mut self,
		name: &str,
		values: Vec<ValueId>,
		span: Option<crate::SourceSpan>,
	) -> Result<ValueId, SemanticError> {
		let types = values
			.iter()
			.map(|id| {
				if let Type::Scalar(ty) = self.ty(*id)? {
					Ok(*ty)
				} else {
					Err(SemanticError::new(
						ErrorKind::Type,
						"builtin requires scalar arguments",
					))
				}
			})
			.collect::<Result<Vec<_>, _>>()?;
		let ty = ScalarType::function_result(name, &types).map_err(SemanticError::from)?;
		self.emit_one(
			K::Builtin {
				name: name.into(),
				arguments: values,
			},
			Type::Scalar(ty),
			span,
		)
	}
	fn short_circuit(
		&mut self,
		operator: syntax::BinaryOperator,
		left: &Expression,
		right: &Expression,
		span: Option<crate::SourceSpan>,
	) -> Result<ValueId, SemanticError> {
		let left = self.expr(left)?;
		let (binding, merge) = self.begin_short_circuit(operator, left, span)?;
		let value = self.expr(right)?;
		self.finish_short_circuit(binding, merge, value, span)
	}
	fn begin_short_circuit(
		&mut self,
		operator: syntax::BinaryOperator,
		left: ValueId,
		span: Option<crate::SourceSpan>,
	) -> Result<(Binding, ssa::BlockId), SemanticError> {
		if self.ty(left)? != &Type::Scalar(ScalarType::Bool) {
			return Err(SemanticError::new(
				ErrorKind::Type,
				"logical operand must be bool",
			));
		}
		let binding = self.slot(
			"<short-circuit>".into(),
			Type::Scalar(ScalarType::Bool),
			true,
			ssa::Interface::Local,
			false,
		)?;
		self.effect(
			K::Store {
				place: binding.place.clone(),
				value: left,
				memory: self.memory,
				initializing: true,
			},
			span,
		)?;
		let rhs = self.new_block()?;
		let merge = self.new_block()?;
		if operator == syntax::BinaryOperator::And {
			self.branch(left, rhs, merge, span)?;
		} else {
			self.branch(left, merge, rhs, span)?;
		}
		self.switch_block(rhs)?;
		Ok((binding, merge))
	}
	fn finish_short_circuit(
		&mut self,
		binding: Binding,
		merge: ssa::BlockId,
		value: ValueId,
		span: Option<crate::SourceSpan>,
	) -> Result<ValueId, SemanticError> {
		if self.ty(value)? != &binding.ty {
			return Err(SemanticError::new(
				ErrorKind::Type,
				"logical operand must be bool",
			));
		}
		self.effect(
			K::Store {
				place: binding.place.clone(),
				value,
				memory: self.memory,
				initializing: false,
			},
			span,
		)?;
		self.jump(merge)?;
		self.switch_block(merge)?;
		self.emit_one(
			K::Load {
				place: binding.place,
				memory: self.memory,
			},
			binding.ty,
			span,
		)
	}
	// Check skipped operands without executing their domain-sensitive arithmetic.
	fn constant_type(&self, expression: &Expression) -> Result<ScalarType, SemanticError> {
		match &expression.kind {
			E::Number(text) => Ok(ScalarValue::parse_number(text)
				.map_err(SemanticError::from)?
				.ty()),
			E::BitString(text) => Ok(ScalarValue::bitstring(text)
				.map_err(SemanticError::from)?
				.ty()),
			E::Bool(_) => Ok(ScalarType::Bool),
			E::Name(_) => Ok(self.const_eval(expression)?.ty()),
			E::Unary(operator, value) => self
				.constant_type(value)?
				.unary_result(*operator)
				.map_err(SemanticError::from),
			E::Binary(operator, left, right) => self
				.constant_type(left)?
				.binary_result(*operator, self.constant_type(right)?)
				.map_err(SemanticError::from),
			E::Call(name, arguments) => {
				let types = arguments
					.iter()
					.map(|arg| self.constant_type(arg))
					.collect::<Result<Vec<_>, _>>()?;
				ScalarType::function_result(name, &types).map_err(SemanticError::from)
			}
			E::Cast(ty, value) => {
				let Type::Scalar(target) = self.resolve_type(ty)? else {
					return Err(SemanticError::new(
						ErrorKind::Type,
						"scalar constant cast required",
					));
				};
				if !self.constant_type(value)?.can_explicitly_cast_to(target) {
					return Err(SemanticError::new(ErrorKind::Type, "invalid scalar cast"));
				}
				Ok(target)
			}
			_ => Err(SemanticError::new(
				ErrorKind::Type,
				"compile-time scalar constant required",
			)),
		}
	}
	pub fn const_eval(&self, expression: &Expression) -> Result<ScalarValue, SemanticError> {
		match &expression.kind {
			E::Number(text) => ScalarValue::parse_number(text).map_err(SemanticError::from),
			E::BitString(text) => ScalarValue::bitstring(text).map_err(SemanticError::from),
			E::Bool(value) => Ok(ScalarValue::boolean(*value)),
			E::Name(name) => {
				let special = match name.as_str() {
					"pi" | "π" => Some(std::f64::consts::PI),
					"tau" | "τ" => Some(std::f64::consts::TAU),
					"euler" | "ℇ" => Some(std::f64::consts::E),
					_ => None,
				};
				special.map_or_else(
					|| {
						match self.binding(name) {
							Ok(binding) => binding.constant,
							Err(_) => self.type_constants.get(name).copied(),
						}
						.ok_or_else(|| {
							SemanticError::new(ErrorKind::Type, "compile-time constant required")
						})
					},
					|value| {
						ScalarValue::floating(FloatWidth::F64, value).map_err(SemanticError::from)
					},
				)
			}
			E::Unary(operator, value) => self
				.const_eval(value)?
				.unary(*operator)
				.map_err(SemanticError::from),
			E::Binary(operator, left, right) => {
				let left = self.const_eval(left)?;
				if matches!(
					operator,
					syntax::BinaryOperator::And | syntax::BinaryOperator::Or
				) {
					left.ty()
						.binary_result(*operator, self.constant_type(right)?)
						.map_err(SemanticError::from)?;
					let operation = if *operator == syntax::BinaryOperator::And {
						quest_mathcore::scalar::BooleanOperation::And
					} else {
						quest_mathcore::scalar::BooleanOperation::Or
					};
					let value = quest_mathcore::scalar::boolean(
						left.to_bool().map_err(SemanticError::from)?,
						operation,
						|| {
							self.const_eval(right)?
								.to_bool()
								.map_err(SemanticError::from)
						},
					)?;
					return Ok(ScalarValue::boolean(value));
				}
				left.binary(*operator, &self.const_eval(right)?)
					.map_err(SemanticError::from)
			}
			E::Call(name, arguments) => {
				let values = arguments
					.iter()
					.map(|argument| self.const_eval(argument))
					.collect::<Result<Vec<_>, _>>()?;
				ScalarValue::function(name, &values).map_err(SemanticError::from)
			}
			E::Cast(ty, value) => {
				let Type::Scalar(ty) = self.resolve_type(ty)? else {
					return Err(SemanticError::new(
						ErrorKind::Type,
						"scalar constant cast required",
					));
				};
				self.const_eval(value)?
					.cast(ty)
					.map_err(SemanticError::from)
			}
			_ => Err(SemanticError::new(
				ErrorKind::Type,
				"compile-time scalar constant required",
			)),
		}
	}
	pub fn positive_size(&self, expression: &Expression) -> Result<usize, SemanticError> {
		let value = self
			.const_eval(expression)?
			.to_i128()
			.map_err(SemanticError::from)?;
		let size = usize::try_from(value)
			.map_err(|_| SemanticError::new(ErrorKind::Type, "positive size required"))?;
		if size == 0 {
			Err(SemanticError::new(
				ErrorKind::Type,
				"positive size required",
			))
		} else {
			Ok(size)
		}
	}
	pub fn resolve_type(&self, ty: &syntax::Type) -> Result<Type, SemanticError> {
		Self::resolve_type_with(ty, &|expr| self.positive_size(expr))
	}

	/// Builder signatures carry literal dimensions. Source declarations can
	/// also use constants from the surrounding module.
	pub(super) fn resolve_type_with(
		ty: &syntax::Type,
		size: &impl Fn(&Expression) -> Result<usize, SemanticError>,
	) -> Result<Type, SemanticError> {
		match ty {
			syntax::Type::Scalar(kind, width) => {
				let size = width.as_deref().map_or_else(
					|| {
						Ok(if *kind == syntax::ScalarKind::Bit {
							1
						} else {
							64
						})
					},
					size,
				)?;
				if *kind == syntax::ScalarKind::Bool {
					if width.is_some() {
						return Err(SemanticError::new(ErrorKind::Type, "bool has no width"));
					}
					return Ok(Type::Scalar(ScalarType::Bool));
				}
				if *kind == syntax::ScalarKind::Float {
					return Ok(Type::Scalar(ScalarType::Float(match size {
						32 => FloatWidth::F32,
						64 => FloatWidth::F64,
						_ => {
							return Err(SemanticError::new(
								ErrorKind::Type,
								"float width must be 32 or 64",
							));
						}
					})));
				}
				let width =
					Width::new(u8::try_from(size).map_err(|_| {
						SemanticError::new(ErrorKind::Type, "scalar width exceeds 64")
					})?)
					.map_err(SemanticError::from)?;
				let scalar = match kind {
					syntax::ScalarKind::Bit => ScalarType::Bit(width),
					syntax::ScalarKind::Int => ScalarType::Int(width),
					syntax::ScalarKind::Uint => ScalarType::Uint(width),
					syntax::ScalarKind::Angle => ScalarType::Angle(width),
					_ => return Err(SemanticError::invalid("invalid scalar kind")),
				};
				Ok(Type::Scalar(scalar))
			}
			syntax::Type::Qubit(count) => Ok(Type::Qubit(count.as_deref().map_or(Ok(1), size)?)),
			syntax::Type::Array {
				element,
				dimensions,
				..
			} => {
				let Type::Scalar(element) = Self::resolve_type_with(element, size)? else {
					return Err(SemanticError::new(
						ErrorKind::Type,
						"array element type must be scalar",
					));
				};
				let dimensions = dimensions.iter().map(size).collect::<Result<Vec<_>, _>>()?;
				if dimensions.is_empty() {
					return Err(SemanticError::new(
						ErrorKind::Type,
						"array requires dimensions",
					));
				}
				Ok(Type::Array {
					element,
					dimensions,
				})
			}
		}
	}
}
impl From<crate::classical::ValueError> for SemanticError {
	fn from(error: crate::classical::ValueError) -> Self {
		Self::new(ErrorKind::Numerical, error.to_string())
	}
}
