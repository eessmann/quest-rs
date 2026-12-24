//! Fixed, bounded classical comparison of complete `KvN` and Carleman histories.
#![allow(
	clippy::arithmetic_side_effects,
	clippy::indexing_slicing,
	clippy::too_many_lines,
	clippy::suboptimal_flops,
	reason = "Fixed five-coordinate shapes and checked phase admission precede bounded numerical loops"
)]
use crate::{
	CfdError,
	cases::physical_model::PhysicalModel,
	cases::{Case, CaseId, CaseRequest, ReferenceRequest},
	configuration_space::configuration::ConfigurationGrid,
	histories::classical_history::{ReferenceBudget, solve_reference},
	histories::stream_history::{HistoryRowDynamics as _, HistoryStreamLimits},
	histories::temporal_layout::{TemporalGrid, TemporalLayout, TemporalOrder},
	lift::{
		AdapterEvidence, AdmittedLift, EnsembleKind, EnsembleReference, InitialEnsemble, KvnLift,
		Lift, LiftAdapter, LiftKind, LiftLimits, LiftOutcome, LiftReadout, LiftRequest,
		ReadoutTime,
	},
	polynomial::PolynomialEvidence,
	readout::coordinate_values::DataIdentity,
};
use quest_numerics::{Complex64, SparseLimits};
use serde::{Deserialize, Serialize};
use std::time::Instant;
const BYTES: usize = 268_435_456;
const WORK: usize = 10_000_000_000;
const CONSTRUCTOR: usize = 8 * 1024 * 1024;
const T: f64 = 0.01;
const CENTER: [f64; 5] = [0.04, -0.03, 0.02, 0.05, -0.01];
/// Reserved for the fixed five-coordinate physical model's own matrices.
const MODEL: usize = 64 * 1024;
const fn invalid() -> CfdError {
	CfdError::InvalidInput("paired history fixed fixture, finite arithmetic or admission")
}
fn add(a: usize, b: usize) -> Result<usize, CfdError> {
	a.checked_add(b).ok_or_else(invalid)
}
fn mul(a: usize, b: usize) -> Result<usize, CfdError> {
	a.checked_mul(b).ok_or_else(invalid)
}
fn real(n: usize) -> Result<f64, CfdError> {
	Ok(f64::from(u32::try_from(n).map_err(|_| invalid())?))
}
const fn finite(x: f64) -> Result<f64, CfdError> {
	if x.is_finite() { Ok(x) } else { Err(invalid()) }
}
/// One externally timed subprocess row.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum PairedHistoryRequest {
	EnsembleReference {
		steps: usize,
	},
	History {
		lift: LiftKind,
		/// Truncation order of a Carleman lift, which a `KvN` lift does not have.
		carleman_order: Option<usize>,
		slabs: usize,
		temporal_order: usize,
	},
}
/// Component caps may be lowered; raising the frozen hard ceilings rejects.
#[derive(Clone, Copy, Debug, Serialize)]
pub struct PairedHistoryLimits {
	pub max_bytes: usize,
	pub max_work: usize,
	pub max_source_work: usize,
	pub max_physical_work: usize,
	pub max_drift_calls: usize,
}
impl Default for PairedHistoryLimits {
	fn default() -> Self {
		Self {
			max_bytes: BYTES,
			max_work: WORK,
			max_source_work: 1_000_000_000,
			max_physical_work: 100_000_000_000,
			max_drift_calls: 1_000_000,
		}
	}
}
/// The sampled ensemble that every row starts from, not a continuum regularization proof.
#[derive(Debug, Serialize)]
pub struct CommonEnsemble {
	pub sample_count: usize,
	pub support_count: usize,
	/// Of the grid, the centre and the width.
	pub identity: DataIdentity,
	pub coordinate_mean: Vec<f64>,
	pub covariance_trace: f64,
	pub energy: f64,
	pub probability: f64,
	pub outer_occupation: f64,
}
/// What a row observed at one time. The variants never share a field (ADR-0013).
#[derive(Debug, Serialize)]
#[serde(tag = "observed", rename_all = "lowercase")]
pub enum PairedObservation {
	/// The common ensemble's classical trajectories.
	Classical(EnsembleReference),
	/// A history's interpolated amplitudes, read out by its own lift.
	History {
		slab: usize,
		interpolation_norm_upper: f64,
		#[serde(flatten)]
		readout: LiftReadout,
	},
}
/// Completed reference evidence; quantum and convergence flags remain false.
#[derive(Debug, Serialize)]
pub struct PairedHistoryRow {
	pub schema: &'static str,
	pub request: PairedHistoryRequest,
	pub physical_dimension: usize,
	pub history_dimension: Option<usize>,
	pub initial: CommonEnsemble,
	pub observations: Vec<PairedObservation>,
	pub history_relative_residual: Option<f64>,
	pub modeled_peak_bytes: usize,
	pub history_reference_work: usize,
	/// Separate stored-assembly/interval-bound allowance, not part of query or solve work.
	pub history_assembly_work_allowance: usize,
	pub source_query_work: usize,
	pub physical_reference_work: usize,
	pub physical_drift_calls: usize,
	pub constructor_work_allowance: usize,
	pub extraction_probe_error: Option<f64>,
	/// Physical scale of a Carleman lift, twice the greatest norm of any sample.
	pub carleman_scale: Option<f64>,
	/// Greatest error of a Carleman lift's initial moment recovery, against the samples' moments.
	pub moment_recovery_error: Option<f64>,
	pub nonlinear_initial_action: Option<f64>,
	pub limits: PairedHistoryLimits,
	pub elapsed_seconds: f64,
	pub quantum_execution: bool,
	pub convergence_certified: bool,
	pub truncation_evidence: &'static str,
}
fn grid(slabs: usize, temporal_order: usize) -> Result<TemporalGrid, CfdError> {
	TemporalGrid::new(T, slabs, TemporalOrder::try_from(temporal_order)?)
}
/// Drift calls and modeled work of every sample's trajectories: one to a quarter of the
/// horizon, and one to its end.
fn reference_charges(steps: usize) -> Result<(usize, usize), CfdError> {
	let integrated = mul(243, add(steps, steps / 4)?)?;
	let calls = mul(4, integrated)?;
	Ok((calls, add(mul(calls, 100_000)?, mul(integrated, 1024)?)?))
}
fn check_request(
	request: PairedHistoryRequest,
	limits: PairedHistoryLimits,
) -> Result<Option<usize>, CfdError> {
	let hard = PairedHistoryLimits::default();
	if limits.max_bytes < CONSTRUCTOR
		|| limits.max_bytes > hard.max_bytes
		|| limits.max_work > hard.max_work
		|| limits.max_source_work > hard.max_source_work
		|| limits.max_physical_work > hard.max_physical_work
		|| limits.max_drift_calls > hard.max_drift_calls
	{
		return Err(invalid());
	}
	match request {
		PairedHistoryRequest::EnsembleReference { steps } => {
			if ![256, 512].contains(&steps) {
				return Err(invalid());
			}
			let (calls, work) = reference_charges(steps)?;
			if calls > limits.max_drift_calls || work > limits.max_physical_work {
				return Err(invalid());
			}
			Ok(None)
		}
		PairedHistoryRequest::History {
			lift,
			carleman_order,
			slabs,
			temporal_order,
		} => {
			if ![(1, 1), (2, 1), (1, 2)].contains(&(slabs, temporal_order)) {
				return Err(invalid());
			}
			let n = match (lift, carleman_order) {
				(LiftKind::Kvn, None) => 243,
				(LiftKind::Carleman, Some(2)) => 20,
				(LiftKind::Carleman, Some(3)) => 55,
				(LiftKind::Carleman, Some(4)) => 125,
				_ => return Err(invalid()),
			};
			let total = TemporalLayout::new(&grid(slabs, temporal_order)?, n)?.dimension();
			if limits.max_drift_calls < 2048 || limits.max_physical_work < 204_800_000 {
				return Err(invalid());
			}
			if mul(mul(mul(total, total)?, total)?, 8)? > limits.max_work {
				return Err(invalid());
			}
			Ok(Some(total))
		}
	}
}
/// The frozen case and the frozen sampled ensemble, for either lift.
fn fixture() -> Result<Case, CfdError> {
	CaseRequest {
		reynolds: Some(100),
		..CaseRequest::new(CaseId::Smoke)
	}
	.admit()?
	.assemble()
}
fn admit_lift(kind: LiftKind, carleman_order: Option<usize>) -> Result<AdmittedLift, CfdError> {
	LiftRequest {
		ensemble: Some(EnsembleKind::Sampled),
		center: Some(CENTER.to_vec()),
		configuration_extent: Some(0.2),
		configuration_cells: Some(1),
		configuration_order: Some(2),
		regularization_width: Some(0.55),
		carleman_order,
		..LiftRequest::new(kind)
	}
	.admit()
}
const fn lift_limits(limits: PairedHistoryLimits) -> LiftLimits {
	LiftLimits {
		max_dimension: 243,
		max_entries: 50_000,
		max_bytes: limits.max_bytes.saturating_sub(CONSTRUCTOR),
	}
}
fn common_ensemble(
	model: &dyn PhysicalModel,
	ensemble: &InitialEnsemble,
) -> Result<CommonEnsemble, CfdError> {
	let InitialEnsemble::Sampled(samples) = ensemble else {
		return Err(invalid());
	};
	let (grid, bump) = (samples.grid(), samples.bump());
	let amplitudes = grid.initial_bump(bump.center(), bump.width())?;
	let observables = grid.observables(&amplitudes, |state| model.energy(state))?;
	Ok(CommonEnsemble {
		sample_count: grid.dimension(),
		support_count: samples.support(),
		identity: ensemble.identity(),
		coordinate_mean: observables.coordinate_means,
		covariance_trace: finite(observables.coordinate_variances.iter().sum())?,
		energy: finite(observables.mean_kinetic_energy)?,
		probability: finite(observables.probability)?,
		outer_occupation: finite(observables.boundary_probability)?,
	})
}
/// Bounds on one generator sampled from a drift on the whole grid, and on applying it once.
struct GeneratorCosts {
	row_entries: usize,
	entries: usize,
	/// Of the largest single sparse operation.
	sparse_work: usize,
	work: usize,
}
// Each component is admitted before the generator allocates. Physical drift calls
// are charged separately; these bounds cover assembly, sparse sorting and readout.
fn generator_costs(grid: &ConfigurationGrid) -> Result<GeneratorCosts, CfdError> {
	let n = grid.dimension();
	let mut max_row = 0;
	for row in 0..grid.axis_dimension() {
		max_row = max_row.max(grid.axis_derivative_row(row).ok_or_else(invalid)?.len());
	}
	let samples = mul(n, grid.axes())?;
	let entries = mul(samples, max_row)?;
	let levels = add(
		usize::try_from(entries.checked_ilog2().unwrap_or(0)).map_err(|_| invalid())?,
		2,
	)?;
	let sorting = mul(
		2,
		add(mul(mul(entries, levels)?, 16)?, mul(add(n, 1)?, 8)?)?,
	)?;
	let assembly = add(mul(entries, 128)?, mul(samples, 64)?)?;
	let matvec = add(mul(entries, 8)?, mul(n, 2)?)?;
	let readout = mul(n, 32)?;
	Ok(GeneratorCosts {
		row_entries: mul(grid.axes(), max_row)?,
		entries,
		sparse_work: sorting.max(matvec),
		work: add(add(sorting, assembly)?, add(matvec, readout)?)?,
	})
}
fn nonlinear_action(
	lift: &KvnLift<'_>,
	model: &dyn PhysicalModel,
	limits: PairedHistoryLimits,
) -> Result<f64, CfdError> {
	// Independent original-force polarization. This is bounded reference assembly only.
	let grid = lift.grid();
	let costs = generator_costs(grid)?;
	if costs.work > limits.max_source_work {
		return Err(invalid());
	}
	let bound = mul(243, 3)?;
	if bound > limits.max_drift_calls || mul(bound, 100_000)? > limits.max_physical_work {
		return Err(invalid());
	}
	let sparse_limits = SparseLimits {
		max_dimension: 243,
		max_entries: costs.entries,
		max_bytes: CONSTRUCTOR,
		max_work: costs.sparse_work,
	};
	let zero = model.drift(&[0.; 5])?;
	let generator = grid.generator_from(
		5,
		|a| {
			let negative = a.iter().map(|x| -x).collect::<Vec<_>>();
			let plus = model.drift(a)?;
			let minus = model.drift(&negative)?;
			Ok(plus
				.iter()
				.zip(minus)
				.zip(&zero)
				.map(|((p, m), z)| 0.5 * (p + m - 2. * z))
				.collect())
		},
		sparse_limits,
	)?;
	let bump = lift.ensemble().bump();
	let initial = grid.initial_bump(bump.center(), bump.width())?;
	let action = generator.matvec(&initial, sparse_limits)?;
	finite(action.iter().map(Complex64::norm_sqr).sum::<f64>().sqrt())
}
/// What a lift's stored side charges a history for.
struct StoredCosts {
	row_entries: usize,
	row_work: usize,
	/// Of the generator, its initial vector and one row query.
	bytes: usize,
	/// Before any row: the generator, the initial vector and the nonlinear diagnostic.
	initial_work: usize,
}
impl StoredCosts {
	fn new(lift: &Lift<'_>) -> Result<Self, CfdError> {
		let n = lift.dimension();
		let initial_bytes = mul(n, size_of::<Complex64>())?;
		match lift.adapter() {
			LiftAdapter::Kvn(kvn) => {
				let costs = generator_costs(kvn.grid())?;
				// A compressed row holds one offset, and an index and a value for each entry.
				let generator_bytes = add(
					mul(costs.entries, size_of::<(usize, Complex64)>())?,
					add(mul(add(n, 1)?, size_of::<usize>())?, 4096)?,
				)?;
				Ok(Self {
					row_entries: costs.row_entries,
					row_work: mul(costs.row_entries, 16)?,
					bytes: add(generator_bytes, initial_bytes)?,
					initial_work: mul(costs.work, 2)?,
				})
			}
			LiftAdapter::Carleman(carleman) => {
				let stored = carleman.stored()?;
				let order = carleman.layout().order();
				Ok(Self {
					row_entries: stored.max_row_entries(),
					row_work: stored.row_query_work(),
					bytes: add(
						add(stored.retained_bytes()?, stored.row_query_bytes())?,
						initial_bytes,
					)?,
					initial_work: mul(mul(243, n)?, add(256, mul(160, order)?)?)?,
				})
			}
		}
	}
	fn admit_work(
		&self,
		layout: TemporalLayout,
		limits: PairedHistoryLimits,
	) -> Result<usize, CfdError> {
		let n = layout.configuration_dimension();
		// Each of the two readouts can visit every generator row twice.
		let rows = mul(add(mul(layout.dimension(), 2)?, mul(n, 4)?)?, self.row_work)?;
		let readout = mul(mul(2, n)?, mul(layout.nodes_per_slab() + 1, 512)?)?;
		let work = add(add(rows, readout)?, self.initial_work)?;
		if work > limits.max_source_work {
			return Err(invalid());
		}
		Ok(work)
	}
}
/// Check that everything a lift keeps besides its stored side fits the fixed envelope.
fn admit_envelope(lift: &Lift<'_>) -> Result<(), CfdError> {
	let streamed = lift
		.streamed_history(HistoryStreamLimits::default())?
		.resources()
		.peak_managed_bytes;
	let initial = lift.initial().costs().retained_bytes;
	if add(add(MODEL, streamed)?, initial)? > CONSTRUCTOR {
		return Err(invalid());
	}
	Ok(())
}
struct SolvedHistory {
	observations: Vec<PairedObservation>,
	relative_residual: f64,
	peak_bytes: usize,
	reference_work: usize,
}
fn solve_history(
	lift: &Lift<'_>,
	costs: &StoredCosts,
	limits: PairedHistoryLimits,
) -> Result<SolvedHistory, CfdError> {
	let layout = lift.layout();
	let external = add(CONSTRUCTOR, costs.bytes)?;
	// Reserve the complete duplicate-triplet construction, not just the final CSR.
	// 512 bytes/contribution covers simultaneous COO, sort, compressed arrays and
	// iterator/index scratch.
	let total = layout.dimension();
	let entries = add(
		mul(total, layout.nodes_per_slab() + 1)?,
		mul(total, costs.row_entries)?,
	)?;
	let assembly_peak = add(
		external,
		add(
			mul(entries, 512)?,
			add(mul(add(total, lift.dimension())?, 128)?, 4096)?,
		)?,
	)?;
	if assembly_peak > limits.max_bytes {
		return Err(invalid());
	}
	let history = lift.stored_history(SparseLimits {
		max_dimension: 972,
		max_entries: 200_000,
		max_bytes: assembly_peak.checked_sub(CONSTRUCTOR).ok_or_else(invalid)?,
		max_work: 1_000_000_000,
	})?;
	let reference = solve_reference(
		&history,
		ReferenceBudget {
			max_dimension: 972,
			max_bytes: limits.max_bytes.checked_sub(external).ok_or_else(invalid)?,
			max_work: limits.max_work,
			relative_residual: 1e-10,
		},
	)?;
	let mut observations = crate::resources::storage::reserved(2, invalid)?;
	for (slab, fraction) in [(0, real(layout.slabs())? / 4.), (layout.slabs() - 1, 1.)] {
		let weights = layout.interpolation(slab, fraction)?;
		let readout = lift.read(ReadoutTime::Interpolated(weights), &reference.solution)?;
		if matches!(&readout, LiftReadout::Moments(moments) if moments.imaginary_residue > 1e-10) {
			return Err(invalid());
		}
		observations.push(PairedObservation::History {
			slab,
			interpolation_norm_upper: weights.norm_upper_bound(),
			readout,
		});
	}
	Ok(SolvedHistory {
		observations,
		relative_residual: reference.relative_residual,
		peak_bytes: add(reference.modeled_peak_bytes, external)?.max(assembly_peak),
		reference_work: reference.modeled_work,
	})
}
/// Execute one fixed complete-coordinate classical reference row.
///
/// No quantum measurement/execution or convergence certificate is produced.
/// # Errors
/// Rejects unsupported rows, finite-domain failures and any frozen budget violation.
pub fn run_paired_history_row(
	request: PairedHistoryRequest,
	limits: PairedHistoryLimits,
) -> Result<PairedHistoryRow, CfdError> {
	let dimension = check_request(request, limits)?;
	let started = Instant::now();
	let case = fixture()?;
	let model = case.model();
	// Either lift would transport the same ensemble, so a classical row asks the default one.
	let admitted = match request {
		PairedHistoryRequest::EnsembleReference { .. } => admit_lift(LiftKind::Kvn, None)?,
		PairedHistoryRequest::History {
			lift,
			carleman_order,
			..
		} => admit_lift(lift, carleman_order)?,
	};
	let ensemble = admitted.initial_ensemble(&case, lift_limits(limits))?;
	let mut result = PairedHistoryRow {
		schema: "quest-cfd-paired-history-row-v3",
		request,
		physical_dimension: model.dimension(),
		history_dimension: dimension,
		initial: common_ensemble(model, &ensemble)?,
		observations: Vec::new(),
		history_relative_residual: None,
		modeled_peak_bytes: CONSTRUCTOR,
		history_reference_work: 0,
		history_assembly_work_allowance: 0,
		source_query_work: 0,
		physical_reference_work: 0,
		physical_drift_calls: 0,
		constructor_work_allowance: 100_000_000,
		extraction_probe_error: None,
		carleman_scale: None,
		moment_recovery_error: None,
		nonlinear_initial_action: None,
		limits,
		elapsed_seconds: 0.,
		quantum_execution: false,
		convergence_certified: false,
		truncation_evidence: "the ensemble's Carleman truncation is unverified; compare independent order differences, not a single-trajectory certificate",
	};
	match request {
		PairedHistoryRequest::EnsembleReference { steps } => {
			let total = u32::try_from(steps).map_err(|_| invalid())?;
			for steps in [total / 4, total] {
				result.observations.push(PairedObservation::Classical(
					ensemble.classical_reference(
						model,
						ReferenceRequest {
							dt: T / f64::from(total),
							steps,
							max_work: limits.max_physical_work,
						},
					)?,
				));
			}
			(result.physical_drift_calls, result.physical_reference_work) =
				reference_charges(steps)?;
		}
		PairedHistoryRequest::History {
			slabs,
			temporal_order,
			..
		} => {
			let grid = grid(slabs, temporal_order)?;
			result.history_assembly_work_allowance = 1_000_000_000;
			let LiftOutcome::Lifted(lift) = admitted.lift(&case, &grid, lift_limits(limits))?
			else {
				return Err(invalid());
			};
			let PolynomialEvidence::Extracted(extraction) = &lift.evidence().polynomial else {
				return Err(invalid());
			};
			result.extraction_probe_error = Some(extraction.independent_probe_max_error);
			result.physical_drift_calls = extraction.drift_evaluations;
			admit_envelope(&lift)?;
			let costs = StoredCosts::new(&lift)?;
			result.source_query_work = costs.admit_work(lift.layout(), limits)?;
			if let LiftAdapter::Kvn(kvn) = lift.adapter() {
				let action = nonlinear_action(kvn, model, limits)?;
				if action <= 1e-12 {
					return Err(invalid());
				}
				result.nonlinear_initial_action = Some(action);
				// The diagnostic's polarization, then the stored generator's own samples.
				result.physical_drift_calls += 487 + 243;
			}
			if let AdapterEvidence::Carleman(evidence) = &lift.evidence().adapter {
				let moments = &evidence.initial_moments;
				result.carleman_scale = Some(evidence.carleman_scale);
				let squares = moments.second_moment_error.ok_or_else(invalid)?;
				result.moment_recovery_error = Some(moments.coordinate_error.max(squares));
			}
			result.physical_reference_work = mul(result.physical_drift_calls, 100_000)?;
			if result.physical_drift_calls > limits.max_drift_calls
				|| result.physical_reference_work > limits.max_physical_work
			{
				return Err(invalid());
			}
			let solved = solve_history(&lift, &costs, limits)?;
			result.observations = solved.observations;
			result.history_relative_residual = Some(solved.relative_residual);
			result.modeled_peak_bytes = solved.peak_bytes;
			result.history_reference_work = solved.reference_work;
		}
	}
	result.elapsed_seconds = started.elapsed().as_secs_f64();
	Ok(result)
}

#[cfg(test)]
#[allow(
	clippy::panic_in_result_fn,
	reason = "Independent fixture identities intentionally fail tests by assertion"
)]
mod tests {
	use super::*;
	#[test]
	fn the_fixed_model_fits_its_reservation() -> Result<(), CfdError> {
		assert!(crate::geometry::bdm::PeriodicBdm1::assemble(0.01)?.retained_bytes()? <= MODEL);
		Ok(())
	}
	#[test]
	fn independent_nonlinear_action_fits_declared_source_budget() -> Result<(), CfdError> {
		let case = fixture()?;
		let limits = PairedHistoryLimits::default();
		let LiftOutcome::Lifted(lift) =
			admit_lift(LiftKind::Kvn, None)?.lift(&case, &grid(1, 1)?, lift_limits(limits))?
		else {
			return Err(invalid());
		};
		let LiftAdapter::Kvn(kvn) = lift.adapter() else {
			return Err(invalid());
		};
		assert!(nonlinear_action(kvn, case.model(), limits)? > 1e-12);
		assert!(
			nonlinear_action(
				kvn,
				case.model(),
				PairedHistoryLimits {
					max_source_work: 1,
					..limits
				}
			)
			.is_err()
		);
		Ok(())
	}
	#[test]
	fn fixed_counts_and_caps_are_checked_before_work() -> Result<(), CfdError> {
		for (lift, carleman_order, sizes) in [
			(LiftKind::Kvn, None, [486, 972, 729]),
			(LiftKind::Carleman, Some(2), [40, 80, 60]),
			(LiftKind::Carleman, Some(3), [110, 220, 165]),
			(LiftKind::Carleman, Some(4), [250, 500, 375]),
		] {
			for ((slabs, temporal_order), n) in [(1, 1), (2, 1), (1, 2)].into_iter().zip(sizes) {
				assert_eq!(
					check_request(
						PairedHistoryRequest::History {
							lift,
							carleman_order,
							slabs,
							temporal_order
						},
						PairedHistoryLimits::default()
					)?,
					Some(n)
				);
			}
		}
		assert!(
			check_request(
				PairedHistoryRequest::EnsembleReference { steps: 512 },
				PairedHistoryLimits {
					max_drift_calls: 1,
					..Default::default()
				}
			)
			.is_err()
		);
		assert!(
			check_request(
				PairedHistoryRequest::History {
					lift: LiftKind::Kvn,
					carleman_order: None,
					slabs: 2,
					temporal_order: 1
				},
				PairedHistoryLimits {
					max_work: 7_346_640_383,
					..Default::default()
				}
			)
			.is_err()
		);
		Ok(())
	}
}
