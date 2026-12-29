//! Compositional typed subroutine signatures. Nested pairs admit arbitrary arity.
use super::{
	Array, Builder, Classical, E, ErrorKind, Expr, PhantomData, ProgramId, S, SemanticError,
	SharedExpression, expression, syntax,
};
mod sealed {
	pub trait Sealed {
		const SLOTS: usize = 1;
	}
}
/// A checked signature assembled from scalar values, array references and nested pairs.
pub trait Signature: sealed::Sealed + Clone {
	/// Typed handles passed to the definition closure.
	type Parameters;
	/// Typed values/references supplied by the caller.
	type Arguments;
	#[doc(hidden)]
	fn parameters(
		&self,
		builder: &mut Builder,
	) -> Result<(Self::Parameters, Vec<syntax::Parameter>), SemanticError>;
	#[doc(hidden)]
	fn arguments(
		&self,
		builder: &Builder,
		arguments: Self::Arguments,
	) -> Result<Vec<syntax::Expression>, SemanticError>;
}
/// A classical value parameter; the type and width remain indexed by Rust.
#[derive(Debug, Clone)]
pub struct ValueParameter<T: Classical>(PhantomData<T>);
impl<T: Classical> Default for ValueParameter<T> {
	fn default() -> Self {
		Self::new()
	}
}
impl<T: Classical> ValueParameter<T> {
	#[must_use]
	pub const fn new() -> Self {
		Self(PhantomData)
	}
}
impl<T: Classical> sealed::Sealed for ValueParameter<T> {}
impl<T: Classical> Signature for ValueParameter<T> {
	type Parameters = Expr<T>;
	type Arguments = Expr<T>;
	fn parameters(
		&self,
		b: &mut Builder,
	) -> Result<(Expr<T>, Vec<syntax::Parameter>), SemanticError> {
		let name = b.symbol("value")?;
		let declaration = syntax::Parameter {
			name: name.clone(),
			ty: T::syntax_type()?,
			mutable: false,
		};
		let handle = b.wrap(SharedExpression::leaf(
			expression(E::Name(name)),
			b.expression_limits,
		)?);
		Ok((handle, vec![declaration]))
	}
	fn arguments(&self, b: &Builder, a: Expr<T>) -> Result<Vec<syntax::Expression>, SemanticError> {
		b.check(a.owner)?;
		Ok(vec![a.expression.materialize(b.expression_limits)?])
	}
}
/// A fixed-size array reference with explicit mutability and indexed element type.
#[derive(Debug, Clone)]
pub struct ArrayRef<T: Classical, const N: usize> {
	mutable: bool,
	marker: PhantomData<T>,
}
impl<T: Classical, const N: usize> ArrayRef<T, N> {
	#[must_use]
	pub const fn mutable() -> Self {
		Self {
			mutable: true,
			marker: PhantomData,
		}
	}
	#[must_use]
	pub const fn readonly() -> Self {
		Self {
			mutable: false,
			marker: PhantomData,
		}
	}
}
impl<T: Classical, const N: usize> sealed::Sealed for ArrayRef<T, N> {}
impl<T: Classical, const N: usize> Signature for ArrayRef<T, N> {
	type Parameters = Array<T>;
	type Arguments = Array<T>;
	fn parameters(
		&self,
		b: &mut Builder,
	) -> Result<(Array<T>, Vec<syntax::Parameter>), SemanticError> {
		if N == 0 {
			return Err(SemanticError::new(ErrorKind::Type, "empty array reference"));
		}
		let name = b.symbol("reference")?;
		let declaration = syntax::Parameter {
			name: name.clone(),
			ty: syntax::Type::Array {
				element: Box::new(T::syntax_type()?),
				dimensions: vec![expression(E::Number(N.to_string()))],
				reference: true,
			},
			mutable: self.mutable,
		};
		Ok((
			Array {
				owner: b.owner,
				name,
				marker: PhantomData,
			},
			vec![declaration],
		))
	}
	fn arguments(
		&self,
		b: &Builder,
		a: Array<T>,
	) -> Result<Vec<syntax::Expression>, SemanticError> {
		b.check(a.owner)?;
		Ok(vec![expression(E::Name(a.name))])
	}
}
impl sealed::Sealed for () {
	const SLOTS: usize = 0;
}
impl Signature for () {
	type Parameters = ();
	type Arguments = ();
	fn parameters(&self, _: &mut Builder) -> Result<((), Vec<syntax::Parameter>), SemanticError> {
		Ok(((), Vec::new()))
	}
	fn arguments(&self, _: &Builder, (): ()) -> Result<Vec<syntax::Expression>, SemanticError> {
		Ok(Vec::new())
	}
}
impl<A: Signature, B: Signature> sealed::Sealed for (A, B) {
	const SLOTS: usize = A::SLOTS.saturating_add(B::SLOTS);
}
impl<A: Signature, B: Signature> Signature for (A, B) {
	type Parameters = (A::Parameters, B::Parameters);
	type Arguments = (A::Arguments, B::Arguments);
	fn parameters(
		&self,
		b: &mut Builder,
	) -> Result<(Self::Parameters, Vec<syntax::Parameter>), SemanticError> {
		let (left, mut declarations) = self.0.parameters(b)?;
		let (right, right_declarations) = self.1.parameters(b)?;
		declarations.extend(right_declarations);
		Ok(((left, right), declarations))
	}
	fn arguments(
		&self,
		b: &Builder,
		(a, c): Self::Arguments,
	) -> Result<Vec<syntax::Expression>, SemanticError> {
		let mut values = self.0.arguments(b, a)?;
		values.extend(self.1.arguments(b, c)?);
		Ok(values)
	}
}
fn signature_type(ty: &syntax::Type) -> Result<crate::ssa::Type, SemanticError> {
	crate::semantic::compile::Compiler::resolve_type_with(ty, &|expr| {
		let E::Number(text) = &expr.kind else {
			return Err(SemanticError::invalid("nonliteral builder dimension"));
		};
		text.parse::<usize>()
			.ok()
			.filter(|n| *n > 0)
			.ok_or_else(|| SemanticError::new(ErrorKind::Type, "invalid builder dimension"))
	})
}

/// Builder-owned definition with a compositional parameter list and scalar return type.
#[derive(Debug, Clone)]
pub struct Subroutine<Sig: Signature, R: Classical> {
	owner: ProgramId,
	name: String,
	signature: Sig,
	marker: PhantomData<R>,
}
// As for GateImports, the common linked finish must replace the old
// public consumer before these methods become inherent.
#[doc(hidden)]
pub trait ProcedureImports {
	/// Import a void procedure.
	/// # Errors
	/// Rejects invalid module scope, names, limits or a mismatched signature or result.
	fn import_procedure<Sig: Signature>(
		&mut self,
		name: &str,
		signature: Sig,
		handle: crate::Routine<crate::Effectful>,
	) -> Result<Procedure<Sig>, SemanticError>;
	/// Import a subroutine with a scalar result.
	/// # Errors
	/// Rejects invalid module scope, names, limits or a mismatched signature or result.
	fn import_subroutine<Sig: Signature, R: Classical>(
		&mut self,
		name: &str,
		signature: Sig,
		handle: crate::Routine<crate::Effectful>,
	) -> Result<Subroutine<Sig, R>, SemanticError>;
	/// Import a subroutine with a ranked array result.
	/// # Errors
	/// Rejects invalid module scope, names, limits or a mismatched signature or result.
	fn import_array_subroutine<Sig: Signature, T: Classical, const R: usize>(
		&mut self,
		name: &str,
		signature: Sig,
		shape: [usize; R],
		handle: crate::Routine<crate::Effectful>,
	) -> Result<ArraySubroutine<Sig, T, R>, SemanticError>;
}

impl ProcedureImports for Builder {
	fn import_procedure<Sig: Signature>(
		&mut self,
		name: &str,
		signature: Sig,
		handle: crate::Routine<crate::Effectful>,
	) -> Result<Procedure<Sig>, SemanticError> {
		let name = self.declare_procedure(name, &signature, None, handle)?;
		Ok(Procedure {
			owner: self.owner,
			name,
			signature,
		})
	}

	fn import_subroutine<Sig: Signature, R: Classical>(
		&mut self,
		name: &str,
		signature: Sig,
		handle: crate::Routine<crate::Effectful>,
	) -> Result<Subroutine<Sig, R>, SemanticError> {
		let name = self.declare_procedure(name, &signature, Some(R::syntax_type()?), handle)?;
		Ok(Subroutine {
			owner: self.owner,
			name,
			signature,
			marker: PhantomData,
		})
	}

	fn import_array_subroutine<Sig: Signature, T: Classical, const R: usize>(
		&mut self,
		name: &str,
		signature: Sig,
		shape: [usize; R],
		handle: crate::Routine<crate::Effectful>,
	) -> Result<ArraySubroutine<Sig, T, R>, SemanticError> {
		let result = super::ranked::array_type::<T>(&shape, false)?;
		let name = self.declare_procedure(name, &signature, Some(result), handle)?;
		Ok(ArraySubroutine {
			owner: self.owner,
			name,
			signature,
			shape,
			marker: PhantomData,
		})
	}
}

impl Builder {
	fn declare_procedure<Sig: Signature>(
		&mut self,
		name: &str,
		signature: &Sig,
		result: Option<syntax::Type>,
		handle: crate::Routine<crate::Effectful>,
	) -> Result<String, SemanticError> {
		if self.depth != 0 {
			return Err(SemanticError::new(
				ErrorKind::Type,
				"procedure import requires module scope",
			));
		}
		// Bound expansion of nested pairs before building parameter names
		// and expressions. Full source and owner storage is admitted at link.
		let limits = self.expression_limits;
		if Sig::SLOTS > limits.slots
			|| Sig::SLOTS > limits.nodes
			|| handle.num_qubits() > limits.qubits
			|| Sig::SLOTS
				.checked_mul(size_of::<syntax::Parameter>())
				.and_then(|n| n.checked_add(size_of::<syntax::Statement>()))
				.and_then(|n| {
					n.checked_add(size_of::<crate::semantic::declarations::Declaration>())
				})
				.is_none_or(|bytes| bytes > limits.storage_bytes)
		{
			return Err(SemanticError::budget("procedure import interface"));
		}
		let (_, parameters) = signature.parameters(self)?;
		let result_type = result
			.as_ref()
			.map_or(Ok(crate::ssa::Type::Void), signature_type)?;
		handle.check_signature(
			parameters.iter().map(|param| {
				let ty = signature_type(&param.ty)?;
				let reference = matches!(
					param.ty,
					syntax::Type::Qubit(_)
						| syntax::Type::Array {
							reference: true,
							..
						}
				);
				Ok((ty, reference, param.mutable))
			}),
			&result_type,
		)?;
		let name = self.symbol(name)?;
		self.push(S::ProcedureImport {
			name: name.clone(),
			parameters,
			result,
			capture: self.imports.len(),
		});
		self.imports
			.push(crate::semantic::declarations::Declaration::Procedure(
				handle,
			));
		Ok(name)
	}

	/// Define a subroutine with any nested combination of value/reference parameters.
	/// # Errors
	/// Rejects non-module definitions, invalid signature types and body failures; shared admission checks reference capabilities.
	pub fn define_subroutine<Sig: Signature, R: Classical>(
		&mut self,
		name: &str,
		signature: Sig,
		body: impl FnOnce(&mut Self, Sig::Parameters) -> Result<Expr<R>, SemanticError>,
	) -> Result<Subroutine<Sig, R>, SemanticError> {
		if self.depth != 0 {
			return Err(SemanticError::new(
				ErrorKind::Type,
				"subroutine requires module scope",
			));
		}
		let name = self.symbol(name)?;
		let (handles, parameters) = signature.parameters(self)?;
		let body = self.body(|b| {
			let result = body(b, handles)?;
			b.check(result.owner)?;
			b.push(S::Return(Some(
				result.expression.materialize(b.expression_limits)?,
			)));
			Ok(())
		})?;
		self.push(S::Subroutine {
			name: name.clone(),
			parameters,
			result: Some(R::syntax_type()?),
			body,
		});
		Ok(Subroutine {
			owner: self.owner,
			name,
			signature,
			marker: PhantomData,
		})
	}
	/// Call a compositional signature without copying referenced array storage.
	/// # Errors
	/// Rejects foreign handles; shared admission checks array shape, mutability and alias capabilities.
	pub fn call_subroutine<Sig: Signature, R: Classical>(
		&self,
		function: &Subroutine<Sig, R>,
		arguments: Sig::Arguments,
	) -> Result<Expr<R>, SemanticError> {
		self.check(function.owner)?;
		let values = function.signature.arguments(self, arguments)?;
		Ok(self.wrap(SharedExpression::leaf(
			expression(E::Call(function.name.clone(), values)),
			self.expression_limits,
		)?))
	}
}

/// One scalar quantum-reference parameter.
#[derive(Debug, Clone, Copy)]
pub struct QubitParameter;
/// A fixed-size quantum register reference parameter.
#[derive(Debug, Clone, Copy)]
pub struct QubitArrayParameter<const N: usize>;
fn quantum_parameter(
	b: &mut Builder,
	count: Option<usize>,
) -> Result<(super::Qubit, syntax::Parameter), SemanticError> {
	if count == Some(0) {
		return Err(SemanticError::new(
			ErrorKind::Type,
			"empty quantum reference",
		));
	}
	let name = b.symbol("quantum")?;
	let declaration = syntax::Parameter {
		name: name.clone(),
		ty: syntax::Type::Qubit(count.map(|n| Box::new(expression(E::Number(n.to_string()))))),
		mutable: true,
	};
	Ok((
		super::Qubit {
			owner: b.owner,
			expression: expression(E::Name(name)),
		},
		declaration,
	))
}
fn quantum_argument(b: &Builder, q: super::Qubit) -> Result<syntax::Expression, SemanticError> {
	b.check(q.owner)?;
	Ok(q.expression)
}
impl sealed::Sealed for QubitParameter {}
impl Signature for QubitParameter {
	type Parameters = super::Qubit;
	type Arguments = super::Qubit;
	fn parameters(
		&self,
		b: &mut Builder,
	) -> Result<(Self::Parameters, Vec<syntax::Parameter>), SemanticError> {
		let (handle, declaration) = quantum_parameter(b, None)?;
		Ok((handle, vec![declaration]))
	}
	fn arguments(
		&self,
		b: &Builder,
		q: Self::Arguments,
	) -> Result<Vec<syntax::Expression>, SemanticError> {
		Ok(vec![quantum_argument(b, q)?])
	}
}
impl<const N: usize> sealed::Sealed for QubitArrayParameter<N> {}
impl<const N: usize> Signature for QubitArrayParameter<N> {
	type Parameters = super::Qubit;
	type Arguments = super::Qubit;
	fn parameters(
		&self,
		b: &mut Builder,
	) -> Result<(Self::Parameters, Vec<syntax::Parameter>), SemanticError> {
		let (handle, declaration) = quantum_parameter(b, Some(N))?;
		Ok((handle, vec![declaration]))
	}
	fn arguments(
		&self,
		b: &Builder,
		q: Self::Arguments,
	) -> Result<Vec<syntax::Expression>, SemanticError> {
		Ok(vec![quantum_argument(b, q)?])
	}
}
/// Builder-owned effectful procedure with no return value.
#[derive(Debug, Clone)]
pub struct Procedure<Sig: Signature> {
	owner: ProgramId,
	name: String,
	signature: Sig,
}
impl Builder {
	/// Define a procedure over any compositional classical/quantum signature.
	/// # Errors
	/// Rejects nested definitions and body failures; shared admission checks effects and reference capabilities.
	pub fn define_procedure<Sig: Signature>(
		&mut self,
		name: &str,
		signature: Sig,
		body: impl FnOnce(&mut Self, Sig::Parameters) -> Result<(), SemanticError>,
	) -> Result<Procedure<Sig>, SemanticError> {
		if self.depth != 0 {
			return Err(SemanticError::new(
				ErrorKind::Type,
				"procedure requires module scope",
			));
		}
		let name = self.symbol(name)?;
		let (handles, parameters) = signature.parameters(self)?;
		let body = self.body(|b| body(b, handles))?;
		self.push(S::Subroutine {
			name: name.clone(),
			parameters,
			result: None,
			body,
		});
		Ok(Procedure {
			owner: self.owner,
			name,
			signature,
		})
	}
	/// Call a void procedure and retain its effects in source order.
	/// # Errors
	/// Rejects foreign identities; shared admission checks quantum arity, mutability and unitary contexts.
	pub fn call_procedure<Sig: Signature>(
		&mut self,
		function: &Procedure<Sig>,
		arguments: Sig::Arguments,
	) -> Result<(), SemanticError> {
		self.check(function.owner)?;
		let values = function.signature.arguments(self, arguments)?;
		self.push(S::Expression(expression(E::Call(
			function.name.clone(),
			values,
		))));
		Ok(())
	}
}

/// A fixed-shape, rank-indexed classical array reference parameter.
#[derive(Debug, Clone)]
pub struct RankedArrayRef<T: Classical, const R: usize> {
	shape: [usize; R],
	mutable: bool,
	marker: PhantomData<T>,
}
impl<T: Classical, const R: usize> RankedArrayRef<T, R> {
	#[must_use]
	pub const fn mutable(shape: [usize; R]) -> Self {
		Self {
			shape,
			mutable: true,
			marker: PhantomData,
		}
	}
	#[must_use]
	pub const fn readonly(shape: [usize; R]) -> Self {
		Self {
			shape,
			mutable: false,
			marker: PhantomData,
		}
	}
}
impl<T: Classical, const R: usize> sealed::Sealed for RankedArrayRef<T, R> {}
impl<T: Classical, const R: usize> Signature for RankedArrayRef<T, R> {
	type Parameters = super::RankedArray<T, R>;
	type Arguments = super::RankedArray<T, R>;
	fn parameters(
		&self,
		b: &mut Builder,
	) -> Result<(Self::Parameters, Vec<syntax::Parameter>), SemanticError> {
		let name = b.symbol("ranked_reference")?;
		let ty = super::ranked::array_type::<T>(&self.shape, true)?;
		let declaration = syntax::Parameter {
			name: name.clone(),
			ty,
			mutable: self.mutable,
		};
		Ok((
			super::RankedArray {
				owner: b.owner,
				expression: expression(E::Name(name)),
				shape: self.shape,
				marker: PhantomData,
			},
			vec![declaration],
		))
	}
	fn arguments(
		&self,
		b: &Builder,
		array: Self::Arguments,
	) -> Result<Vec<syntax::Expression>, SemanticError> {
		b.check(array.owner)?;
		if array.shape != self.shape {
			return Err(SemanticError::new(ErrorKind::Type, "reference array shape"));
		}
		Ok(vec![array.expression])
	}
}

/// Builder-owned subroutine returning a fixed-rank array value.
#[derive(Debug, Clone)]
pub struct ArraySubroutine<Sig: Signature, T: Classical, const R: usize> {
	owner: ProgramId,
	name: String,
	signature: Sig,
	shape: [usize; R],
	marker: PhantomData<T>,
}
impl Builder {
	/// Define a subroutine returning an array by value.
	/// # Errors
	/// Rejects invalid scope, shapes, foreign handles and body failures.
	pub fn define_array_subroutine<Sig: Signature, T: Classical, const R: usize>(
		&mut self,
		name: &str,
		signature: Sig,
		shape: [usize; R],
		body: impl FnOnce(&mut Self, Sig::Parameters) -> Result<super::RankedArray<T, R>, SemanticError>,
	) -> Result<ArraySubroutine<Sig, T, R>, SemanticError> {
		if self.depth != 0 {
			return Err(SemanticError::new(
				ErrorKind::Type,
				"subroutine requires module scope",
			));
		}
		let ty = super::ranked::array_type::<T>(&shape, false)?;
		let name = self.symbol(name)?;
		let (handles, parameters) = signature.parameters(self)?;
		let body = self.body(|b| {
			let result = body(b, handles)?;
			b.check(result.owner)?;
			if result.shape != shape {
				return Err(SemanticError::new(ErrorKind::Type, "array return shape"));
			}
			b.push(S::Return(Some(result.expression)));
			Ok(())
		})?;
		self.push(S::Subroutine {
			name: name.clone(),
			parameters,
			result: Some(ty),
			body,
		});
		Ok(ArraySubroutine {
			owner: self.owner,
			name,
			signature,
			shape,
			marker: PhantomData,
		})
	}
	/// Call an array-valued subroutine with a compositional signature.
	/// # Errors
	/// Rejects foreign handles and argument shape mismatch; admission checks reference capabilities.
	pub fn call_array_subroutine<Sig: Signature, T: Classical, const R: usize>(
		&self,
		function: &ArraySubroutine<Sig, T, R>,
		arguments: Sig::Arguments,
	) -> Result<super::RankedArray<T, R>, SemanticError> {
		self.check(function.owner)?;
		let values = function.signature.arguments(self, arguments)?;
		Ok(super::RankedArray {
			owner: self.owner,
			expression: expression(E::Call(function.name.clone(), values)),
			shape: function.shape,
			marker: PhantomData,
		})
	}
}
