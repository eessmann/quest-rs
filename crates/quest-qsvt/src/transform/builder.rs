use super::{Route, StandardConvention, ValidatedTransform, routes};
use crate::encoding::{Missing, OperandLayout, ProjectedEncoding};
use crate::{Error, Result};
use quest_qsp::{ControlSequence, PhaseSequence};

/// Builder state retaining an owned encoding; constructed by `encoding()`.
#[derive(Debug)]
pub struct SuppliedEncoding(pub(super) ProjectedEncoding);
/// Builder state retaining a typed standard phase sequence.
#[derive(Debug)]
pub struct StandardRecipe<C: StandardConvention>(PhaseSequence<C>);
/// Builder state retaining generalized controls and an explicit route.
#[derive(Debug)]
pub struct GeneralizedRecipe {
	controls: ControlSequence,
	meaning: crate::transform::RouteMeaning,
	route: Route,
}

/// Consuming builder: supply one encoding and one typed sequence/route before
/// `build` becomes available. Physical operands can be supplied independently.
/// ```compile_fail
/// quest_qsvt::transform::TransformBuilder::new().build();
/// ```
#[derive(Debug)]
pub struct TransformBuilder<E = Missing, R = Missing> {
	pub(super) encoding: E,
	pub(super) recipe: R,
	pub(super) layout: Option<OperandLayout>,
}
impl Default for TransformBuilder {
	fn default() -> Self {
		Self::new()
	}
}
impl TransformBuilder {
	/// Begin with neither encoding nor route supplied.
	#[must_use]
	pub const fn new() -> Self {
		Self {
			encoding: Missing,
			recipe: Missing,
			layout: None,
		}
	}
}
impl<R> TransformBuilder<Missing, R> {
	/// Consume the source encoding. Clone it explicitly when building several routes.
	#[must_use]
	pub fn encoding(self, encoding: ProjectedEncoding) -> TransformBuilder<SuppliedEncoding, R> {
		TransformBuilder {
			encoding: SuppliedEncoding(encoding),
			recipe: self.recipe,
			layout: self.layout,
		}
	}
}
impl<E, R> TransformBuilder<E, R> {
	/// Choose physical operands; `build()` checks source width and auxiliary use.
	/// Omit this to use [`OperandLayout::canonical`].
	#[must_use]
	pub fn operands(mut self, layout: OperandLayout) -> Self {
		self.layout = Some(layout);
		self
	}
}
impl<E> TransformBuilder<E, Missing> {
	/// Select a standard route with an admitted, convention-typed QSP sequence.
	///
	/// Even degree extracts on the right space; odd degree maps right to left.
	/// Numerical phase-conversion diagnostics are retained separately from any
	/// upstream polynomial certificate.
	#[must_use]
	pub fn standard<C: StandardConvention>(
		self,
		sequence: PhaseSequence<C>,
	) -> TransformBuilder<E, StandardRecipe<C>> {
		TransformBuilder {
			encoding: self.encoding,
			recipe: StandardRecipe(sequence),
			layout: self.layout,
		}
	}
	fn generalized<
		V: crate::transform::ResponseArgument,
		P: crate::transform::ResponseComponent,
	>(
		self,
		response: crate::transform::RouteResponse<V, P>,
		route: Route,
	) -> TransformBuilder<E, GeneralizedRecipe> {
		TransformBuilder {
			encoding: self.encoding,
			recipe: {
				let (controls, meaning) = response.into_parts();
				GeneralizedRecipe {
					controls,
					meaning,
					route,
				}
			},
			layout: self.layout,
		}
	}
	/// Select `p(B)` on a common logical space, for `B = A / alpha`.
	///
	/// Building requires numerical whole-oracle Hermiticity, projector
	/// agreement, and ordered left/right basis agreement at fixed `1e-12`.
	#[must_use]
	pub fn direct(
		self,
		controls: crate::transform::RouteResponse<crate::transform::HermitianArgument>,
	) -> TransformBuilder<E, GeneralizedRecipe> {
		self.generalized(controls, Route::DirectHermitian)
	}
	/// Select `p([[0, B], [B†, 0]])` on the joint left-then-right logical space.
	#[must_use]
	pub fn hermitianized_full(
		self,
		controls: crate::transform::RouteResponse<crate::transform::HermitianArgument>,
	) -> TransformBuilder<E, GeneralizedRecipe> {
		self.generalized(controls, Route::HermitianizedFull)
	}
	/// Select the right-right block of the Hermitianized polynomial response.
	#[must_use]
	pub fn hermitianized_even(
		self,
		controls: crate::transform::RouteResponse<
			crate::transform::HermitianArgument,
			crate::transform::EvenResponse,
		>,
	) -> TransformBuilder<E, GeneralizedRecipe> {
		self.generalized(controls, Route::HermitianizedEven)
	}
	/// Select the left-right block of the Hermitianized polynomial response.
	#[must_use]
	pub fn hermitianized_odd(
		self,
		controls: crate::transform::RouteResponse<
			crate::transform::HermitianArgument,
			crate::transform::OddResponse,
		>,
	) -> TransformBuilder<E, GeneralizedRecipe> {
		self.generalized(controls, Route::HermitianizedOdd)
	}
	/// Select the reduced response `p(B†B)` on the right logical space.
	/// The supplied control degree remains the transform's reported degree.
	#[must_use]
	pub fn multiplication_even(
		self,
		controls: crate::transform::RouteResponse<crate::transform::GramArgument>,
	) -> TransformBuilder<E, GeneralizedRecipe> {
		self.generalized(controls, Route::MultiplicationEven)
	}
	/// Select `B p(B†B)` from right to left, for `B = A / alpha`.
	///
	/// Retains a bridge projection and a forward source continuation even when
	/// the supplied reduced control degree is zero.
	#[must_use]
	pub fn multiplication_odd(
		self,
		controls: crate::transform::RouteResponse<crate::transform::GramArgument>,
	) -> TransformBuilder<E, GeneralizedRecipe> {
		self.generalized(controls, Route::MultiplicationOdd)
	}
}
impl<C: StandardConvention> TransformBuilder<SuppliedEncoding, StandardRecipe<C>> {
	/// # Errors
	/// Rejects invalid layouts, finite conversion failures, and construction budgets.
	pub fn build(self) -> Result<ValidatedTransform> {
		let encoding = self.encoding.0;
		let layout = checked_layout(self.layout, &encoding, Route::Standard)?;
		routes::standard(encoding, &self.recipe.0, layout)
	}
}
impl TransformBuilder<SuppliedEncoding, GeneralizedRecipe> {
	/// # Errors
	/// Rejects route premises, layout mismatches, and construction budgets.
	pub fn build(self) -> Result<ValidatedTransform> {
		let encoding = self.encoding.0;
		let layout = checked_layout(self.layout, &encoding, self.recipe.route)?;
		let mut result =
			routes::generalized(encoding, &self.recipe.controls, self.recipe.route, layout)?;
		result.meaning = Some(self.recipe.meaning);
		Ok(result)
	}
}
pub(super) fn checked_layout(
	layout: Option<OperandLayout>,
	encoding: &ProjectedEncoding,
	route: Route,
) -> Result<OperandLayout> {
	let layout = match layout {
		Some(layout) => layout,
		None => OperandLayout::canonical(encoding.num_qubits(), route.auxiliary())?,
	};
	if layout.source().len() != encoding.num_qubits()
		|| layout.auxiliary().is_some() != route.auxiliary()
	{
		return Err(Error::Encoding("operand layout does not match route"));
	}
	Ok(layout)
}
