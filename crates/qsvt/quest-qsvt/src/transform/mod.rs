//! Typed QSVT transform routes, response semantics, builders, and optional certification.
mod builder;
#[cfg(feature = "certification")]
mod certification;
mod model;
mod response;
mod routes;

pub use builder::{GeneralizedRecipe, StandardRecipe, SuppliedEncoding, TransformBuilder};
#[cfg(feature = "certification")]
pub use certification::CertifiedStandardRecipe;
pub use model::{
	QueryCounts, Route, StandardConvention, TransformContinuation, TransformEvidence,
	ValidatedTransform,
};
pub use response::{
	ArgumentDomain, ComponentSelection, EvenResponse, FullResponse, GramArgument,
	HermitianArgument, OddResponse, ResponseArgument, ResponseComponent, ResponseEvidence,
	RouteMeaning, RouteResponse, RouteTarget,
};

#[cfg_attr(
	not(test),
	expect(
		dead_code,
		reason = "The new call variant reaches the transform at the #255 switch."
	)
)]
mod retained;
