//! The Carleman lift: the scaled physical state's normalized monomials, up to a truncation order.
#![allow(
	clippy::arithmetic_side_effects,
	clippy::indexing_slicing,
	clippy::suboptimal_flops,
	reason = "One Carleman layout bounds every axis and row; results are checked for finiteness"
)]
use super::{
	LiftLimits,
	ensemble::{InitialEnsemble, SampledEnsemble},
	value::integrate_lifted,
};
use crate::{
	CfdError,
	cases::ReferenceRequest,
	cases::physical_model::PhysicalModel,
	histories::history::{HistoryDynamics as _, HistorySystem},
	histories::temporal_layout::{TemporalGrid, TemporalNodeSide},
	lifting::carleman::{CarlemanLayout, CarlemanLimits, SymmetricCarleman},
	lifting::carleman_certificate::{TruncationCertificate, admit_truncation},
	lifting::carleman_recipe::{CarlemanRecipeLimits, StatelessCarleman},
	polynomial::{CoefficientEvidence, PolynomialOde, ScalingEvidence},
	readout::coordinate_values::{
		AmplitudeRecipe, CoordinateObservable, DataIdentity, DataIdentityHasher, QueryCosts,
		count_word,
	},
	readout::probability_observation::DiagonalRange,
};
use quest_numerics::{Complex64, SparseLimits};
use std::sync::{Arc, OnceLock};

/// What an admitted request decides about a Carleman lift.
#[derive(Clone, Copy, Debug)]
pub(super) struct CarlemanPlan {
	pub order: usize,
	pub scale: Option<f64>,
	pub certify: bool,
	pub horizon: f64,
}

/// The lift whose coordinates are monomials of the scaled physical state.
///
/// Its stored side enumerates every monomial. Its streamed side ranks and unranks them one at a
/// time, and the two share nothing but the readout layout (ADR-0002).
pub struct CarlemanLift<'case> {
	model: &'case dyn PhysicalModel,
	ensemble: InitialEnsemble,
	ode: Arc<PolynomialOde>,
	streamed: Arc<StatelessCarleman>,
	initial: Box<dyn AmplitudeRecipe>,
	/// Enumerated on first use, because a streamed history never needs it.
	stored: OnceLock<SymmetricCarleman>,
	certificate: Option<TruncationCertificate>,
	limits: LiftLimits,
}
impl<'case> CarlemanLift<'case> {
	pub(super) fn new(
		model: &'case dyn PhysicalModel,
		ensemble: InitialEnsemble,
		ode: Arc<PolynomialOde>,
		plan: CarlemanPlan,
		mut scaling: ScalingEvidence,
		coefficients: CoefficientEvidence,
		limits: LiftLimits,
	) -> Result<(Self, CarlemanEvidence), CfdError> {
		let certificate = match &ensemble {
			InitialEnsemble::Point(state) if plan.certify => {
				let admission = admit_truncation(&ode, state, plan.horizon, plan.order)?;
				let certificate = admission
					.certificate
					.ok_or_else(|| CfdError::Unsupported(admission.reason.into()))?;
				scaling = ScalingEvidence {
					scale: Some(certificate.scale()),
					initial_norm: scaling.initial_norm,
					rc_upper: Some(certificate.rc_upper()),
					corrected_forcing_hypothesis: true,
					status: "admitted continuous Carleman truncation scale for recorded polynomial ODE; other errors remain separate".into(),
				};
				Some(certificate)
			}
			_ => None,
		};
		let (scale, scale_source) = match (plan.scale, &certificate, scaling.scale) {
			(Some(scale), ..) => (scale, ScaleSource::Requested),
			(None, Some(certificate), _) => (certificate.scale(), ScaleSource::Certified),
			(None, None, Some(scale)) => (scale, ScaleSource::Experimental),
			(None, None, None) => {
				return Err(CfdError::InvalidInput(
					"every sample is at rest without forcing, so carleman_scale is needed",
				));
			}
		};
		let streamed = Arc::new(StatelessCarleman::new(
			Arc::clone(&ode),
			plan.order,
			scale,
			CarlemanRecipeLimits {
				max_dimension: limits.max_dimension,
				max_bytes: limits.max_bytes,
				..CarlemanRecipeLimits::default()
			},
		)?);
		let initial: Box<dyn AmplitudeRecipe> = match &ensemble {
			InitialEnsemble::Point(state) => Box::new(CarlemanPointRecipe::new(
				Arc::clone(&streamed),
				state.clone(),
			)?),
			InitialEnsemble::Sampled(samples) => Box::new(CarlemanEnsembleRecipe::new(
				Arc::clone(&streamed),
				Arc::clone(samples),
			)?),
		};
		let evidence = CarlemanEvidence {
			carleman_order: plan.order,
			carleman_scale: scale,
			scale_source,
			scaling,
			certificate: certificate.clone(),
			coefficients,
			initial_moments: InitialMoments::recover(initial.as_ref(), &streamed, &ensemble)?,
		};
		let lift = Self {
			model,
			ensemble,
			ode,
			streamed,
			initial,
			stored: OnceLock::new(),
			certificate,
			limits,
		};
		Ok((lift, evidence))
	}
	/// Where the physical coordinates and their squares are.
	#[must_use]
	pub fn layout(&self) -> CarlemanLayout {
		self.streamed.layout()
	}
	/// The physical scale that divides every coordinate.
	#[must_use]
	pub fn scale(&self) -> f64 {
		self.streamed.scale()
	}
	/// One physical coordinate, for a linear reduction.
	/// # Errors
	/// Rejects an axis that is not a physical coordinate.
	pub fn degree_one(&self, axis: usize) -> Result<CarlemanDegreeOne, CfdError> {
		CarlemanDegreeOne::coordinate(self.layout(), self.scale(), axis)
	}
	pub(super) fn streamed(&self) -> &StatelessCarleman {
		&self.streamed
	}
	pub(super) fn initial(&self) -> &dyn AmplitudeRecipe {
		self.initial.as_ref()
	}
	/// Every monomial, enumerated once.
	pub(crate) fn stored(&self) -> Result<&SymmetricCarleman, CfdError> {
		if let Some(stored) = self.stored.get() {
			return Ok(stored);
		}
		let order = self.layout().order();
		let stored = SymmetricCarleman::new(
			Arc::clone(&self.ode),
			order,
			self.scale(),
			CarlemanLimits {
				max_dimension: self.limits.max_dimension,
				max_order: order,
				max_entries: self.limits.max_entries,
				max_bytes: self.limits.max_bytes,
				..CarlemanLimits::default()
			},
		)?;
		Ok(self.stored.get_or_init(|| stored))
	}
	/// The stored side's own initial vector. An ensemble's is a pass over every sample, weighted
	/// by the normalized bump on the whole grid.
	fn stored_initial(&self) -> Result<Vec<f64>, CfdError> {
		let stored = self.stored()?;
		match &self.ensemble {
			InitialEnsemble::Point(state) => stored.lift(state),
			InitialEnsemble::Sampled(ensemble) => {
				let bump = ensemble.bump();
				let amplitudes = ensemble.grid().initial_bump(bump.center(), bump.width())?;
				let mut moments = vec![0.; stored.dimension()];
				for (index, amplitude) in amplitudes.iter().enumerate() {
					let sample = ensemble
						.grid()
						.point(index)
						.ok_or(CfdError::Assembly("ensemble sample index"))?;
					for (row, moment) in moments.iter_mut().enumerate() {
						*moment += amplitude.norm_sqr() * stored.lift_entry(row, &sample)?;
					}
				}
				Ok(moments)
			}
		}
	}
	pub(super) fn stored_history(
		&self,
		grid: &TemporalGrid,
		limits: SparseLimits,
	) -> Result<HistorySystem, CfdError> {
		let initial: Vec<_> = self
			.stored_initial()?
			.into_iter()
			.map(Complex64::from)
			.collect();
		HistorySystem::assemble_dynamics(self.stored()?, &initial, grid, limits)
	}
	/// The stored lifted state at the request's end, and the modeled work it took.
	pub(super) fn integrate(
		&self,
		request: ReferenceRequest,
	) -> Result<(Vec<f64>, usize), CfdError> {
		let stored = self.stored()?;
		integrate_lifted(
			self.stored_initial()?,
			stored.max_generator_entries(),
			request,
			|time, state| stored.drift(time, state),
		)
	}
	pub(super) fn read(
		&self,
		time: f64,
		side: TemporalNodeSide,
		state: &[Complex64],
	) -> Result<MomentReadout, CfdError> {
		let layout = self.layout();
		let real: Vec<_> = state.iter().map(|z| z.re).collect();
		let coordinates = layout.coordinates(&real, self.scale())?;
		let total: f64 = state.iter().map(Complex64::norm_sqr).sum();
		let degree_one: f64 = (0..layout.physical_dimension())
			.filter_map(|axis| layout.degree_one(axis))
			.map(|row| state[row].norm_sqr())
			.sum();
		let degree_one_share = degree_one / total;
		let imaginary_residue = state.iter().fold(0_f64, |sum, z| sum.hypot(z.im));
		if !degree_one_share.is_finite() || !imaginary_residue.is_finite() {
			return Err(CfdError::InvalidInput(
				"zero or nonfinite lifted node block",
			));
		}
		let stored = self.stored()?;
		Ok(MomentReadout {
			time,
			side,
			second_moments: layout.second_moments(&real, self.scale())?,
			energy: self.model.energy(&coordinates)?,
			scale: self.scale(),
			imaginary_residue,
			moment_recovery_defect: stored.moment_recovery_defect(time, &real)?,
			lift_chain_rule_defect: stored.chain_rule_defect(time, &coordinates)?,
			degree_one_share,
			truncation: TruncationStatus::new(self.certificate.as_ref()),
			coordinates,
			provenance: "moment recovery from a truncated Carleman lift's degree-one and degree-two coordinates",
		})
	}
}

/// What a Carleman lift reads out at one time: the ensemble's truncated moments.
///
/// For a point, the coordinates approximate its trajectory.
#[derive(Clone, Debug, serde::Serialize)]
pub struct MomentReadout {
	/// Physical time.
	pub time: f64,
	/// Where in its slab that time was read.
	pub side: TemporalNodeSide,
	/// Every coordinate, recovered from the degree-one coordinates.
	pub coordinates: Vec<f64>,
	/// Every coordinate's second moment, which a lift of order one does not have.
	pub second_moments: Option<Vec<f64>>,
	/// The energy of the recovered coordinates, which leaves out a sampled ensemble's spread.
	pub energy: f64,
	/// The scale that the recovery undid.
	pub scale: f64,
	/// Norm of the node block's imaginary part, which the exact lift does not have.
	pub imaginary_residue: f64,
	/// How far the degree-one derivative is from the drift at the recovered coordinates. An
	/// ensemble's own spread adds to it.
	pub moment_recovery_defect: f64,
	/// How much of the exact chain rule the truncation drops at the recovered coordinates.
	pub lift_chain_rule_defect: f64,
	/// The degree-one coordinates' share of the node block's squared norm.
	pub degree_one_share: f64,
	/// What is known about the truncation.
	pub truncation: TruncationStatus,
	/// What kind of value this is.
	pub provenance: &'static str,
}

/// What a Carleman readout may claim about its truncation.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize)]
pub struct TruncationStatus {
	accuracy_established: bool,
	certified: bool,
	certified_error_bound: Option<f64>,
}
impl TruncationStatus {
	fn new(certificate: Option<&TruncationCertificate>) -> Self {
		Self {
			accuracy_established: false,
			certified: certificate.is_some(),
			certified_error_bound: certificate.map(TruncationCertificate::physical_error_bound),
		}
	}
	/// Always false: a certificate bounds the truncation alone, for the recorded ODE.
	#[must_use]
	pub const fn accuracy_established(&self) -> bool {
		self.accuracy_established
	}
	/// Whether the lift holds a truncation certificate.
	#[must_use]
	pub const fn certified(&self) -> bool {
		self.certified
	}
	/// The certificate's bound on the coordinates' truncation error, up to the horizon.
	#[must_use]
	pub const fn certified_error_bound(&self) -> Option<f64> {
		self.certified_error_bound
	}
}

/// How a Carleman lift was built.
#[derive(Clone, Debug, serde::Serialize)]
pub struct CarlemanEvidence {
	/// The truncation order.
	pub carleman_order: usize,
	/// The physical scale in use.
	pub carleman_scale: f64,
	/// Where that scale comes from.
	pub scale_source: ScaleSource,
	/// How the ensemble's own scale was derived. It says nothing about a requested one.
	pub scaling: ScalingEvidence,
	/// The requested truncation certificate.
	pub certificate: Option<TruncationCertificate>,
	/// Bounds on the ODE's coefficients up to the horizon.
	pub coefficients: CoefficientEvidence,
	/// The initial moments, recovered before any time has passed.
	pub initial_moments: InitialMoments,
}
/// Where a Carleman lift's scale comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ScaleSource {
	/// Twice the greatest norm in the initial ensemble, or a forcing-based one at rest.
	Experimental,
	/// The truncation certificate's.
	Certified,
	/// The request's explicit scale.
	Requested,
}
/// The initial ensemble's moments as the lift recovers them, against its sampled ones.
#[derive(Clone, Debug, serde::Serialize)]
pub struct InitialMoments {
	/// Every coordinate's first moment.
	pub coordinates: Vec<f64>,
	/// Every coordinate's second moment, which a lift of order one does not have.
	pub second_moments: Option<Vec<f64>>,
	/// Greatest difference from the ensemble's own first moments.
	pub coordinate_error: f64,
	/// Greatest difference from the ensemble's own second moments.
	pub second_moment_error: Option<f64>,
}
impl InitialMoments {
	/// Read only the rows the layout addresses, so nothing of the lift's dimension is stored.
	fn recover(
		initial: &dyn AmplitudeRecipe,
		streamed: &StatelessCarleman,
		ensemble: &InitialEnsemble,
	) -> Result<Self, CfdError> {
		let layout = streamed.layout();
		let read = |factor: f64, row: &dyn Fn(usize) -> Option<usize>| {
			(0..layout.physical_dimension())
				.filter_map(row)
				.map(|row| Ok(factor * initial.amplitude(row)?.re))
				.collect::<Result<Vec<_>, CfdError>>()
		};
		let scale = streamed.scale();
		let coordinates = read(scale, &|axis| layout.degree_one(axis))?;
		let second_moments = (layout.order() > 1)
			.then(|| read(scale * scale, &|axis| layout.square(axis)))
			.transpose()?;
		let (first, second) = ensemble.moments();
		let error = |recovered: &[f64], sampled: &[f64]| {
			recovered
				.iter()
				.zip(sampled)
				.fold(0_f64, |error, (a, b)| error.max((a - b).abs()))
		};
		Ok(Self {
			coordinate_error: error(&coordinates, &first),
			second_moment_error: second_moments
				.as_ref()
				.map(|moments| error(moments, &second)),
			coordinates,
			second_moments,
		})
	}
}

fn lift_identity(tag: &str, layout: CarlemanLayout, scale: f64) -> DataIdentityHasher {
	DataIdentity::hasher(tag)
		.word(count_word(layout.physical_dimension()))
		.word(count_word(layout.order()))
		.word(scale.to_bits())
}

/// One physical state's normalized monomials, one amplitude at a time.
#[derive(Clone, Debug)]
pub struct CarlemanPointRecipe {
	hierarchy: Arc<StatelessCarleman>,
	state: Vec<f64>,
	costs: QueryCosts,
	identity: DataIdentity,
}
impl CarlemanPointRecipe {
	/// # Errors
	/// Rejects a state of another dimension or with a nonfinite coordinate, and overflowing costs.
	pub fn new(hierarchy: Arc<StatelessCarleman>, state: Vec<f64>) -> Result<Self, CfdError> {
		if state.len() != hierarchy.physical_dimension() || state.iter().any(|x| !x.is_finite()) {
			return Err(CfdError::InvalidInput("lifted physical state"));
		}
		Ok(Self {
			costs: monomial_costs(
				&hierarchy,
				size_of_val(state.as_slice()).saturating_add(size_of::<Self>()),
				state.len(),
			)?,
			identity: lift_identity("carleman-point", hierarchy.layout(), hierarchy.scale())
				.words(state.iter().map(|value| value.to_bits()))
				.finish(),
			hierarchy,
			state,
		})
	}
}
impl AmplitudeRecipe for CarlemanPointRecipe {
	fn dimension(&self) -> usize {
		self.hierarchy.dimension()
	}
	/// Retained bytes include the shared hierarchy.
	fn costs(&self) -> QueryCosts {
		self.costs
	}
	fn identity(&self) -> DataIdentity {
		self.identity
	}
	fn amplitude(&self, index: usize) -> Result<Complex64, CfdError> {
		Ok(self.hierarchy.lift_entry(index, &self.state)?.into())
	}
}

/// A sampled ensemble's expected normalized monomials, one amplitude at a time.
///
/// The samples' probabilities are products over the axes, and so is every monomial. Each
/// expectation is then a product of one-axis sums, and no query passes over the whole grid.
#[derive(Clone, Debug)]
pub struct CarlemanEnsembleRecipe {
	hierarchy: Arc<StatelessCarleman>,
	ensemble: Arc<SampledEnsemble>,
	costs: QueryCosts,
	identity: DataIdentity,
}
impl CarlemanEnsembleRecipe {
	/// # Errors
	/// Rejects an ensemble over other coordinates than the hierarchy's, and overflowing costs.
	pub fn new(
		hierarchy: Arc<StatelessCarleman>,
		ensemble: Arc<SampledEnsemble>,
	) -> Result<Self, CfdError> {
		let axes = ensemble.grid().axes();
		if axes != hierarchy.physical_dimension() {
			return Err(CfdError::InvalidInput("lifted sampled ensemble"));
		}
		Ok(Self {
			costs: monomial_costs(
				&hierarchy,
				ensemble.retained_bytes().saturating_add(size_of::<Self>()),
				axes.saturating_mul(ensemble.grid().axis_dimension()),
			)?,
			identity: lift_identity("carleman-ensemble", hierarchy.layout(), hierarchy.scale())
				.identity(ensemble.bump().identity())
				.finish(),
			hierarchy,
			ensemble,
		})
	}
}
impl AmplitudeRecipe for CarlemanEnsembleRecipe {
	fn dimension(&self) -> usize {
		self.hierarchy.dimension()
	}
	/// Retained bytes include the shared hierarchy, grid and axis probabilities. The work grows
	/// with the nodes of every axis, and not with the grid's own dimension.
	fn costs(&self) -> QueryCosts {
		self.costs
	}
	fn identity(&self) -> DataIdentity {
		self.identity
	}
	fn amplitude(&self, index: usize) -> Result<Complex64, CfdError> {
		let scale = self.hierarchy.scale();
		Ok(self
			.hierarchy
			.monomial(index, |axis, power| {
				self.ensemble
					.axis_expectation(axis, |x| (x / scale).powi(power))
			})?
			.into())
	}
}
/// The costs of decoding one row and multiplying powers of `powers` values.
fn monomial_costs(
	hierarchy: &StatelessCarleman,
	own_bytes: usize,
	powers: usize,
) -> Result<QueryCosts, CfdError> {
	let resources = hierarchy.resources();
	resources
		.retained_bytes
		.checked_add(own_bytes)
		.zip(
			powers
				.checked_mul(8)
				.and_then(|work| work.checked_add(resources.index_work)),
		)
		.map(|(retained_bytes, query_work)| QueryCosts {
			retained_bytes,
			query_bytes: resources.query_bytes,
			query_work,
		})
		.ok_or(CfdError::InvalidInput("Carleman recipe costs overflow"))
}

/// A weight on each degree-one coordinate of a Carleman lift. No other coordinate is selected.
///
/// What it means depends on the consumer that reads it (ADR-0013), so each constructor says which
/// consumer it is for.
#[derive(Clone, Debug)]
pub struct CarlemanDegreeOne {
	layout: CarlemanLayout,
	/// By axis.
	weights: Vec<f64>,
	range: DiagonalRange,
	identity: DataIdentity,
}
impl CarlemanDegreeOne {
	/// One physical coordinate, under a linear reduction `Σ wᵢzᵢ`: moment recovery.
	///
	/// A Born-rule reduction gives this observable no physical meaning.
	/// # Errors
	/// Rejects an axis that is not a physical coordinate, and an invalid scale.
	pub fn coordinate(layout: CarlemanLayout, scale: f64, axis: usize) -> Result<Self, CfdError> {
		Self::on_axis(layout, axis, checked_scale(scale)?)
	}
	/// The physical coordinates' sum, under a linear reduction `Σ wᵢzᵢ`: moment recovery.
	///
	/// A Born-rule reduction gives this observable no physical meaning.
	/// # Errors
	/// Rejects an invalid scale.
	pub fn sum(layout: CarlemanLayout, scale: f64) -> Result<Self, CfdError> {
		Self::new(
			layout,
			vec![checked_scale(scale)?; layout.physical_dimension()],
		)
	}
	/// One coordinate's share `xₖ²/‖x‖²` of a lifted point, under a Born-rule reduction
	/// `Σ wᵢ|zᵢ|²` conditional on the selected coordinates. It is a population, not a recovery.
	///
	/// A linear reduction reads the scaled coordinate `xₖ/scale` instead.
	/// # Errors
	/// Rejects an axis that is not a physical coordinate.
	pub fn indicator(layout: CarlemanLayout, axis: usize) -> Result<Self, CfdError> {
		Self::on_axis(layout, axis, 1.)
	}
	fn on_axis(layout: CarlemanLayout, axis: usize, weight: f64) -> Result<Self, CfdError> {
		let mut weights = vec![0.; layout.physical_dimension()];
		*weights
			.get_mut(axis)
			.ok_or(CfdError::InvalidInput("axis is not a physical coordinate"))? = weight;
		Self::new(layout, weights)
	}
	fn new(layout: CarlemanLayout, weights: Vec<f64>) -> Result<Self, CfdError> {
		let (lower, upper) = weights
			.iter()
			.fold((f64::INFINITY, f64::NEG_INFINITY), |(lower, upper), &w| {
				(lower.min(w), upper.max(w))
			});
		Ok(Self {
			range: DiagonalRange::new(lower, upper)?,
			identity: DataIdentity::hasher("carleman-degree-one")
				.word(count_word(layout.physical_dimension()))
				.word(count_word(layout.order()))
				.words(weights.iter().map(|weight| weight.to_bits()))
				.finish(),
			layout,
			weights,
		})
	}
}
fn checked_scale(scale: f64) -> Result<f64, CfdError> {
	Some(scale)
		.filter(|scale| scale.is_finite() && *scale > 0.)
		.ok_or(CfdError::InvalidInput(
			"positive finite Carleman scale required",
		))
}
impl CoordinateObservable for CarlemanDegreeOne {
	fn dimension(&self) -> usize {
		self.layout.dimension()
	}
	fn costs(&self) -> QueryCosts {
		QueryCosts {
			retained_bytes: size_of_val(self.weights.as_slice()).saturating_add(size_of::<Self>()),
			query_bytes: 0,
			query_work: 2,
		}
	}
	/// The layout tells a degree-one row in constant time.
	fn selection_work(&self) -> usize {
		1
	}
	fn identity(&self) -> DataIdentity {
		self.identity
	}
	fn range(&self) -> DiagonalRange {
		self.range
	}
	fn value(&self, index: usize) -> Result<Option<f64>, CfdError> {
		if index >= self.layout.dimension() {
			return Err(CfdError::InvalidInput("row outside the Carleman lift"));
		}
		Ok(self.layout.axis(index).map(|axis| self.weights[axis]))
	}
}
