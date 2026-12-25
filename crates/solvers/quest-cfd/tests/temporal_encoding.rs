#![allow(
	clippy::arithmetic_side_effects,
	clippy::indexing_slicing,
	clippy::panic_in_result_fn,
	reason = "Bounded independent interpolation matrices and whole-register assertions"
)]
#[path = "../../../qsvt/quest-qsvt/tests/portfolio_support/mod.rs"]
mod whole_unitary;
use quest_cfd::{
	CfdError,
	histories::stream_history::{HistoryRowDynamics, HistoryStreamLimits, TemporalHistoryRecipe},
	histories::temporal_layout::{TemporalGrid, TemporalNodeSide, TemporalOrder},
	readout::temporal_encoding::{TemporalEncoding, TemporalEncodingLimits},
	readout::temporal_observation::{TemporalInterpolation, TemporalInterpolationLimits},
};
use quest_numerics::{Complex64, SparseFormat, SparseLimits, SparseMatrix};
use quest_qsp::{PhaseSequence, WxSymmetric};
use quest_qsvt::NumericalPolicy;
use quest_qsvt::matching::MatchingEncoding;
use quest_qsvt::replay::{EncodingDescriptor, ReplayEncoding, ReplayTransform};
struct Zero(usize);
impl HistoryRowDynamics for Zero {
	fn dimension(&self) -> usize {
		self.0
	}
	fn max_row_entries(&self) -> usize {
		0
	}
	fn retained_bytes(&self) -> Result<usize, CfdError> {
		Ok(size_of::<Self>())
	}
	fn row_query_bytes(&self) -> usize {
		0
	}
	fn row_query_work(&self) -> usize {
		1
	}
	fn source_entry(&self, _: f64, _: usize) -> Result<Complex64, CfdError> {
		Ok(Complex64::default())
	}
	fn visit_row(
		&self,
		_: f64,
		_: usize,
		_: &mut dyn FnMut(usize, Complex64) -> Result<(), CfdError>,
	) -> Result<(), CfdError> {
		Ok(())
	}
}
fn interpolation(
	n: usize,
	order: usize,
	slab: usize,
	fraction: f64,
) -> Result<TemporalInterpolation, CfdError> {
	let source = Zero(n);
	let history = TemporalHistoryRecipe::new(
		&source,
		&TemporalGrid::new(0.1, 2, TemporalOrder::try_from(order)?)?,
		HistoryStreamLimits::default(),
	)?;
	TemporalInterpolation::new(
		history.layout().interpolation(slab, fraction)?,
		TemporalInterpolationLimits::default(),
	)
}
#[test]
fn structured_time_map_matches_independent_weights_and_complex_interference()
-> Result<(), Box<dyn std::error::Error>> {
	let policy = NumericalPolicy::default();
	let interpolation = interpolation(3, 2, 1, 0.25)?;
	let encoding = TemporalEncoding::new(&interpolation, TemporalEncodingLimits::default())?;
	let weights = [0.375, 0.75, -0.125];
	let entries = (0..3)
		.flat_map(|i| {
			weights
				.into_iter()
				.enumerate()
				.map(move |(a, w)| (i, 9 + a * 3 + i, Complex64::new(w, 0.)))
		})
		.collect();
	let matrix =
		SparseMatrix::from_triplets(3, 18, SparseFormat::Csr, entries, SparseLimits::default())?;
	let reference = MatchingEncoding::from_sparse(&matrix, policy)?;
	let actual =
		quest_qsvt::materialize::materialize_oracle(&encoding.replay_oracle(policy)?, policy)?;
	whole_unitary::whole_register(&encoding)?;
	let descriptor = encoding.descriptor()?;
	let left = descriptor
		.left
		.logical_space::<quest_qsvt::encoding::Left>(descriptor.layout.num_qubits, policy)?;
	let right = descriptor
		.right
		.logical_space::<quest_qsvt::encoding::Right>(descriptor.layout.num_qubits, policy)?;
	for row in 0..3 {
		for col in 0..18 {
			let value = if col >= 9 && col % 3 == row {
				Complex64::new(weights[(col - 9) / 3], 0.)
			} else {
				Complex64::default()
			};
			assert!(
				(actual[(
					left.coordinate_at(row).unwrap(),
					right.coordinate_at(col).unwrap()
				)] * descriptor.normalization
					- value)
					.norm()
					< 2e-12
			);
		}
	}
	// Complex nodal amplitudes interfere before taking probabilities.
	let history = [
		Complex64::new(1., 2.),
		Complex64::new(-0.5, 0.25),
		Complex64::new(0.3, -0.7),
	];
	let coherent = weights
		.into_iter()
		.zip(history)
		.map(|(w, z)| w * z)
		.sum::<Complex64>();
	let mut projected = Complex64::default();
	for a in 0..3 {
		projected += actual[(
			left.coordinate_at(1).unwrap(),
			right.coordinate_at(10 + 3 * a).unwrap(),
		)] * history[a];
	}
	assert!((projected * descriptor.normalization - coherent).norm() < 1e-12);
	let incoherent = weights
		.into_iter()
		.zip(history)
		.map(|(w, z)| w * w * z.norm_sqr())
		.sum::<f64>();
	assert!((coherent.norm_sqr() - incoherent).abs() > 0.1);
	assert_eq!(encoding.resources().record_count, 18);
	assert_eq!(descriptor.source_identity, reference.source_identity());
	Ok(())
}
#[test]
fn temporal_gate_streams_apply_the_direct_kernel_in_both_orientations()
-> Result<(), Box<dyn std::error::Error>> {
	// Two nodes with a weighted pair, two at a one-sided trace, and three with
	// a negative weight.
	for (order, slab, fraction) in [(1, 1, 0.25), (1, 0, 0.0), (2, 1, 0.25)] {
		let encoding = TemporalEncoding::new(
			&interpolation(2, order, slab, fraction)?,
			TemporalEncodingLimits::default(),
		)?;
		whole_unitary::stream_matches_reference(&encoding, |state, adjoint| {
			encoding.apply_reference(state, adjoint, NumericalPolicy::default())
		})?;
	}
	Ok(())
}
// ADR-0002: catches the transform reference falling back to the source's own gates.
#[test]
fn temporal_transform_reference_checks_its_gate_lowering() -> Result<(), Box<dyn std::error::Error>>
{
	let policy = NumericalPolicy::default();
	let encoding = TemporalEncoding::new(
		&interpolation(2, 1, 1, 0.25)?,
		TemporalEncodingLimits::default(),
	)?;
	let sequence = PhaseSequence::<WxSymmetric>::builder(vec![0.17, -0.23, -0.23, 0.17]).build()?;
	let transform = ReplayTransform::new(encoding, sequence, policy)?;
	let dimension = 1_u32 << transform.schedule().num_qubits()?;
	for adjoint in [false, true] {
		let mut reference: Vec<_> = (0..dimension)
			.map(|i| Complex64::new((0.17 * f64::from(i)).sin(), (0.13 * f64::from(i)).cos()))
			.collect();
		let mut gates = reference.clone();
		transform.apply_reference(&mut reference, adjoint, policy)?;
		transform.visit_gates(adjoint, |gate| whole_unitary::apply(&mut gates, gate))?;
		for (a, e) in gates.iter().zip(&reference) {
			assert!((*a - *e).norm() < 1e-11, "adjoint={adjoint}: {a} != {e}");
		}
	}
	Ok(())
}
#[test]
fn temporal_descriptor_is_derived_from_its_own_header() -> Result<(), Box<dyn std::error::Error>> {
	let encoding = TemporalEncoding::new(
		&interpolation(3, 2, 1, 0.25)?,
		TemporalEncodingLimits::default(),
	)?;
	assert_eq!(
		encoding.descriptor()?,
		EncodingDescriptor::from_matching_header(encoding.header())?
	);
	Ok(())
}
#[test]
fn time_recipe_storage_is_constant_and_zero_weights_keep_dummy_failure_sectors()
-> Result<(), Box<dyn std::error::Error>> {
	let small = TemporalEncoding::new(
		&interpolation(2, 1, 0, 0.)?,
		TemporalEncodingLimits::default(),
	)?;
	let large = TemporalEncoding::new(
		&interpolation(257, 2, 1, 0.25)?,
		TemporalEncodingLimits::default(),
	)?;
	assert_eq!(small.retained_bytes()?, large.retained_bytes()?);
	assert!(large.retained_bytes()? < 16_384);
	assert_eq!(small.slab(), 0);
	assert_eq!(small.side(), TemporalNodeSide::SlabLeft);
	assert_eq!(large.slab(), 1);
	assert_eq!(large.side(), TemporalNodeSide::Interior);
	let left_trace = TemporalEncoding::new(
		&interpolation(2, 1, 0, 1.)?,
		TemporalEncodingLimits::default(),
	)?;
	let right_trace = TemporalEncoding::new(
		&interpolation(2, 1, 1, 0.)?,
		TemporalEncodingLimits::default(),
	)?;
	assert_eq!(
		left_trace.physical_time().to_bits(),
		right_trace.physical_time().to_bits()
	);
	assert_eq!(left_trace.side(), TemporalNodeSide::SlabRight);
	assert_eq!(right_trace.side(), TemporalNodeSide::SlabLeft);
	assert_ne!(
		left_trace.descriptor()?.source_identity,
		right_trace.descriptor()?.source_identity
	);
	let descriptor = small.descriptor()?;
	let unitary = quest_qsvt::materialize::materialize_oracle(
		&small.replay_oracle(NumericalPolicy::default())?,
		NumericalPolicy::default(),
	)?;
	for i in 0..2 {
		for j in 0..8 {
			let expected = if i == j { 1. } else { 0. };
			assert!(
				(unitary[(2 * i, 2 * j)] * descriptor.normalization - Complex64::new(expected, 0.))
					.norm()
					< 1e-12
			);
		}
	}
	whole_unitary::whole_register(&small)?;
	let mut forward = 0;
	let mut reverse = 0;
	large.visit_replay(false, &mut |_| {
		forward += 1;
		Ok(())
	})?;
	large.visit_replay(true, &mut |_| {
		reverse += 1;
		Ok(())
	})?;
	assert_eq!(forward, reverse);
	assert_eq!(forward, large.resources().replay_gates);
	assert!(large.resources().preparation_work > 257);
	Ok(())
}
#[test]
fn time_encoding_rejects_before_unbounded_preparation_and_stops_failed_visitors()
-> Result<(), Box<dyn std::error::Error>> {
	let t = interpolation(3, 2, 1, 0.25)?;
	assert!(
		TemporalEncoding::new(
			&t,
			TemporalEncodingLimits {
				max_preparation_work: 1,
				..Default::default()
			}
		)
		.is_err()
	);
	let mut limits = TemporalEncodingLimits::default();
	limits.replay.max_gates = 1;
	assert!(TemporalEncoding::new(&t, limits).is_err());
	limits = TemporalEncodingLimits::default();
	limits.replay.max_bytes = 1;
	assert!(TemporalEncoding::new(&t, limits).is_err());
	let e = TemporalEncoding::new(&t, TemporalEncodingLimits::default())?;
	let mut calls = 0;
	assert!(
		e.visit_replay(false, &mut |_| {
			calls += 1;
			Err(quest_qsvt::Error::Encoding("visitor rejection"))
		})
		.is_err()
	);
	assert_eq!(calls, 1);
	Ok(())
}

#[cfg(feature = "quantum")]
#[test]
fn native_temporal_projection_replays_arbitrary_whole_register_states()
-> Result<(), Box<dyn std::error::Error>> {
	let source = TemporalEncoding::new(
		&interpolation(3, 2, 1, 0.25)?,
		TemporalEncodingLimits::default(),
	)?;
	let width = source.descriptor()?.layout.num_qubits;
	let dimension = 1usize << width;
	let targets = (2..width + 2).rev().collect::<Vec<_>>();
	let physical = |index: usize, control: usize, spectator: usize| {
		targets
			.iter()
			.enumerate()
			.fold(control | (spectator << 1), |v, (b, &t)| {
				v | (((index >> b) & 1) << t)
			})
	};
	let matrix = quest_qsvt::materialize::materialize_oracle(
		&source.replay_oracle(NumericalPolicy::default())?,
		NumericalPolicy::default(),
	)?;
	let mut initial = (0..dimension * 4)
		.map(|i| {
			let x = f64::from(u32::try_from(i).unwrap_or(0));
			Complex64::new((0.13 * x).sin(), (0.17 * x).cos())
		})
		.collect::<Vec<_>>();
	let norm = initial.iter().map(Complex64::norm_sqr).sum::<f64>().sqrt();
	for z in &mut initial {
		*z /= norm;
	}
	let environment = quest::Environment::builder()
		.memory_budget(quest::MemoryBudget::new(64 * 1024 * 1024))
		.build()?;
	let mut register = environment.state_vector(quest::QubitCount::new(width + 2)?)?;
	let mut executor =
		quest::qsvt::replay_native::ReplayGateExecutor::new(&environment, register.num_qubits())?;
	for control in 0..2 {
		let mut expected = initial.clone();
		for spectator in 0..2 {
			for row in 0..dimension {
				expected[physical(row, control, spectator)] = (0..dimension)
					.map(|column| {
						matrix[(row, column)] * initial[physical(column, control, spectator)]
					})
					.sum();
			}
		}
		register.init_pure(&initial)?;
		let allocated = environment.allocated_bytes();
		executor.replay(&mut register, |visit| {
			source.visit_mapped_replay(&targets, 1, control, false, visit)
		})?;
		for (a, b) in register.amplitudes(0, dimension * 4)?.iter().zip(&expected) {
			assert!((*a - *b).norm() < 2e-12);
		}
		executor.replay(&mut register, |visit| {
			source.visit_mapped_replay(&targets, 1, control, true, visit)
		})?;
		for (a, b) in register.amplitudes(0, dimension * 4)?.iter().zip(&initial) {
			assert!((*a - *b).norm() < 2e-12);
		}
		assert_eq!(allocated, environment.allocated_bytes());
	}
	Ok(())
}
