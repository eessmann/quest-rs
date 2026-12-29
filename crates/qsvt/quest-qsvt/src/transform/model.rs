use crate::encoding::{Normalization, OperandLayout, ProjectedEncoding, Projection, matrix};
use crate::materialize::materialize_program;
use crate::{Complex64, Error, Result};
use faer::Mat;
use quest_compile::BoundRegion;
use quest_qsp::{
	ConvertedProjectorPhases, PhaseConvention, PhaseSequence, WxImaginaryU00, WxLaurent,
	WxSymmetric,
};

/// Explicit construction and logical-extraction route.
///
/// See [`TransformBuilder`] for the corresponding consuming builder methods.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
	/// Typed standard QSP phases; output side follows degree parity.
	Standard,
	/// Generalized polynomial of a whole-oracle Hermitian encoding.
	DirectHermitian,
	/// Full Hermitian lift on the ordered direct sum of left and right spaces.
	HermitianizedFull,
	/// Right-right block of the Hermitian lift's polynomial response.
	HermitianizedEven,
	/// Left-right block of the Hermitian lift's polynomial response.
	HermitianizedOdd,
	/// Reduced polynomial in `B†B`, where `B = A / alpha`.
	MultiplicationEven,
	/// `B p(B†B)`, including the intermediate projection and source continuation.
	MultiplicationOdd,
}
impl Route {
	/// Whether the route needs an auxiliary qubit in addition to the response.
	#[must_use]
	pub const fn auxiliary(self) -> bool {
		!matches!(self, Self::Standard | Self::DirectHermitian)
	}
}
/// Distinct counters: polynomial/walk degree, oriented source uses, and retained
/// oracle instructions including structural wrappers and nested source calls.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct QueryCounts {
	/// Phase/control degree; multiplication routes report their reduced degree.
	pub semantic: usize,
	/// Applications of the supplied source in its forward orientation.
	pub source_forward: usize,
	/// Applications of the supplied source's numerical adjoint.
	pub source_adjoint: usize,
	/// Oracle instructions including structural wrappers and nested calls.
	/// This is not a native FFI-call count or a density-operation count.
	pub retained_oracle_calls: usize,
}
/// Finite construction observations, with no automatic theorem implications.
#[derive(Debug, Clone, Copy, Default)]
pub struct TransformEvidence {
	/// Present for direct-route whole-oracle Hermiticity admission.
	pub whole_oracle_hermiticity_residual: Option<f64>,
	/// Present for direct-route left/right projector admission.
	pub projector_agreement_residual: Option<f64>,
	/// Diagnostic roundoff estimate for phase conversion, not an outward
	/// certificate. A source-polynomial certificate does not cover these shifts.
	pub phase_conversion_roundoff_estimate: f64,
}
/// Coherent continuation after the main circuit. A projected continuation
/// carries its bridge and source program together, so neither can be omitted.
#[derive(Debug, Clone)]
#[expect(
	clippy::large_enum_variant,
	reason = "One continuation per staged transform keeps its admitted program inline without another heap allocation"
)]
pub enum TransformContinuation {
	Direct,
	Projected {
		bridge: Box<Projection>,
		program: BoundRegion,
	},
}
/// Owned staged transform. Projection and continuation cannot be implicitly
/// discarded to obtain an oracle. All matrices and circuit bodies are immutable.
/// ```compile_fail
/// fn invalid(transform: quest_qsvt::transform::ValidatedTransform) -> quest_compile::Result<()> {
///     let mut body = quest_compile::QuantumRegionBuilder::new(3, 0)?;
///     body.oracle(&transform, &[], &[])?;
///     Ok(())
/// }
/// ```
#[derive(Debug, Clone)]
pub struct ValidatedTransform {
	pub(super) encoding: ProjectedEncoding,
	pub(super) route: Route,
	pub(super) meaning: Option<crate::transform::RouteMeaning>,
	pub(super) convention: &'static str,
	pub(super) degree: usize,
	pub(super) layout: OperandLayout,
	pub(super) main: BoundRegion,
	pub(super) input: Projection,
	pub(super) continuation_stage: TransformContinuation,
	pub(super) output: Projection,
	pub(super) queries: QueryCounts,
	pub(super) evidence: TransformEvidence,
	#[cfg(feature = "certification")]
	pub(super) projector_certificate:
		Option<std::sync::Arc<quest_qsp::certification::CertifiedProjectorPhases>>,
}
impl ValidatedTransform {
	/// Immutable generalized target, variable, component selection and evidence.
	#[must_use]
	pub const fn route_meaning(&self) -> Option<&crate::transform::RouteMeaning> {
		self.meaning.as_ref()
	}

	/// Evidence for the exact projector rotations and readout stored in this transform.
	/// Imported phase sequences carry no such evidence.
	#[cfg(feature = "certification")]
	#[must_use]
	pub fn projector_certificate(
		&self,
	) -> Option<&quest_qsp::certification::CertifiedProjectorPhases> {
		self.projector_certificate.as_deref()
	}

	/// The owned source encoding, including its original physical normalization.
	#[must_use]
	pub const fn encoding(&self) -> &ProjectedEncoding {
		&self.encoding
	}
	/// Selected route; determines logical input/output spaces and staging.
	#[must_use]
	pub const fn route(&self) -> Route {
		self.route
	}
	/// Original standard phase tag or `ni-generalized-upper-left-final-k`.
	#[must_use]
	pub const fn convention(&self) -> &'static str {
		self.convention
	}
	/// Supplied sequence degree, including reduced degree for multiplication.
	#[must_use]
	pub const fn degree(&self) -> usize {
		self.degree
	}
	/// Ordered source targets and physical response/auxiliary positions.
	#[must_use]
	pub const fn operands(&self) -> &OperandLayout {
		&self.layout
	}
	/// Coherent main circuit, excluding projections and any continuation.
	#[must_use]
	pub const fn main(&self) -> &BoundRegion {
		&self.main
	}
	/// Input embedding and its fixed ancillary controls.
	#[must_use]
	pub const fn input(&self) -> &Projection {
		&self.input
	}
	/// Projection between main and continuation for odd multiplication.
	#[must_use]
	pub const fn bridge(&self) -> Option<&Projection> {
		match &self.continuation_stage {
			TransformContinuation::Direct => None,
			TransformContinuation::Projected { bridge, .. } => Some(bridge),
		}
	}
	/// Final coherent source application for odd multiplication, even at degree zero.
	#[must_use]
	pub const fn continuation(&self) -> Option<&BoundRegion> {
		match &self.continuation_stage {
			TransformContinuation::Direct => None,
			TransformContinuation::Projected { program, .. } => Some(program),
		}
	}
	/// One admitted stage following the main circuit.
	#[must_use]
	pub const fn continuation_stage(&self) -> &TransformContinuation {
		&self.continuation_stage
	}
	/// Logical output extraction after all coherent and projection stages.
	#[must_use]
	pub const fn output(&self) -> &Projection {
		&self.output
	}
	/// Original `alpha`; multiplication routes do not replace it by `alpha²`.
	#[must_use]
	pub const fn normalization(&self) -> Normalization {
		self.encoding.normalization()
	}
	/// Model source invocations, separate from native execution accounting.
	#[must_use]
	pub const fn query_counts(&self) -> QueryCounts {
		self.queries
	}
	/// Numerical construction diagnostics, separate from source certificates.
	#[must_use]
	pub const fn evidence(&self) -> TransformEvidence {
		self.evidence
	}
	/// Independently form the subnormalized logical block in execution order.
	/// This includes the bridge projector and final continuation when present.
	///
	/// The resulting shape is output logical dimension by input logical
	/// dimension. It is neither renormalized nor multiplied by source `alpha`.
	/// Storage scales with the physical Hilbert space, making this a cold
	/// reference rather than a scalable native execution path.
	/// # Errors
	/// Rejects construction budgets and dimension mismatches.
	pub fn materialize_block(&self) -> Result<Mat<Complex64>> {
		self.materialize_block_with_policy(self.encoding.policy())
	}
	pub(crate) fn materialize_block_with_policy(
		&self,
		policy: crate::NumericalPolicy,
	) -> Result<Mat<Complex64>> {
		let dimension = 1usize
			.checked_shl(
				u32::try_from(self.layout.num_qubits())
					.map_err(|_| Error::Budget("transform dimension"))?,
			)
			.ok_or(Error::Budget("transform dimension"))?;
		policy.check(dimension, dimension, 12)?;
		let input = self
			.input
			.materialize_isometry(self.layout.num_qubits(), policy)?;
		let main = materialize_program(&self.main, policy)?;
		let mut current = matrix::multiply(main.as_ref(), input.as_ref(), policy)?;
		if let TransformContinuation::Projected { bridge, program } = &self.continuation_stage {
			let basis = bridge.materialize_isometry(self.layout.num_qubits(), policy)?;
			let logical = matrix::multiply(basis.adjoint(), current.as_ref(), policy)?;
			current = matrix::multiply(basis.as_ref(), logical.as_ref(), policy)?;
			let continuation = materialize_program(program, policy)?;
			current = matrix::multiply(continuation.as_ref(), current.as_ref(), policy)?;
		}
		let output = self
			.output
			.materialize_isometry(self.layout.num_qubits(), policy)?;
		matrix::multiply(output.adjoint(), current.as_ref(), policy)
	}
}

/// Implemented only for the sealed public QSP phase convention markers.
pub trait StandardConvention: PhaseConvention + Sized {
	#[doc(hidden)]
	fn projector_phases(sequence: &PhaseSequence<Self>) -> ConvertedProjectorPhases;
}
impl StandardConvention for WxSymmetric {
	fn projector_phases(sequence: &PhaseSequence<Self>) -> ConvertedProjectorPhases {
		sequence
			.real_parity_wx()
			.projector_phases_with_diagnostics()
	}
}
impl StandardConvention for WxLaurent {
	fn projector_phases(sequence: &PhaseSequence<Self>) -> ConvertedProjectorPhases {
		sequence
			.real_parity_wx()
			.projector_phases_with_diagnostics()
	}
}
impl StandardConvention for WxImaginaryU00 {
	fn projector_phases(sequence: &PhaseSequence<Self>) -> ConvertedProjectorPhases {
		sequence.projector_phases_with_diagnostics()
	}
}
