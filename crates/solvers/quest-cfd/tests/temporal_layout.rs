//! Analytic checks of the one temporal layout shared by stored and streamed histories.
#![allow(
	clippy::arithmetic_side_effects,
	clippy::panic_in_result_fn,
	reason = "Independent Lobatto, quadrature and interpolation identities over bounded fixtures"
)]
use quest_cfd::{
	CfdError,
	histories::history::{HistoryDynamics, HistorySystem},
	histories::stream_history::{HistoryRowDynamics, HistoryStreamLimits, TemporalHistoryRecipe},
	histories::temporal_layout::{TemporalGrid, TemporalLayout, TemporalNodeSide, TemporalOrder},
};
use quest_numerics::{Complex64, SparseLimits};
const ORDERS: [TemporalOrder; 2] = [TemporalOrder::Dg1, TemporalOrder::Dg2];
const TOLERANCE: f64 = 1e-14;

/// Zero dynamics over any lifted dimension, so a test chooses only the layout.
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
	fn visit_row(
		&self,
		_: f64,
		_: usize,
		_: &mut dyn FnMut(usize, Complex64) -> Result<(), CfdError>,
	) -> Result<(), CfdError> {
		Ok(())
	}
	fn source_entry(&self, _: f64, _: usize) -> Result<Complex64, CfdError> {
		Ok(Complex64::default())
	}
}
impl HistoryDynamics for Zero {
	fn dimension(&self) -> usize {
		self.0
	}
	fn max_generator_entries(&self) -> usize {
		0
	}
	fn retained_bytes(&self) -> Result<usize, CfdError> {
		Ok(size_of::<Self>())
	}
	fn visit_generator(
		&self,
		_: f64,
		_: &mut dyn FnMut(usize, usize, Complex64) -> Result<(), CfdError>,
	) -> Result<(), CfdError> {
		Ok(())
	}
	fn visit_source(
		&self,
		_: f64,
		_: &mut dyn FnMut(usize, Complex64) -> Result<(), CfdError>,
	) -> Result<(), CfdError> {
		Ok(())
	}
}
/// Only a history builds a layout; the streamed one costs nothing here.
fn layout(grid: &TemporalGrid, configuration: usize) -> Result<TemporalLayout, CfdError> {
	let dynamics = Zero(configuration);
	let history = TemporalHistoryRecipe::new(&dynamics, grid, HistoryStreamLimits::default())?;
	Ok(history.layout())
}
fn power(x: f64, exponent: usize) -> f64 {
	(0..exponent).map(|_| x).product()
}
fn real(n: usize) -> f64 {
	f64::from(u32::try_from(n).unwrap_or(u32::MAX))
}

#[test]
fn nodes_carry_lobatto_times_and_weights_exact_to_degree_two_q_minus_three() -> Result<(), CfdError>
{
	let (dt, slabs) = (0.4, 3);
	for (order, fractions, reference) in [
		(TemporalOrder::Dg1, vec![0., 1.], vec![1., 1.]),
		(
			TemporalOrder::Dg2,
			vec![0., 0.5, 1.],
			vec![1. / 3., 4. / 3., 1. / 3.],
		),
	] {
		let layout = layout(&TemporalGrid::new(dt * real(slabs), slabs, order)?, 5)?;
		assert_eq!(layout.nodes_per_slab(), fractions.len());
		assert_eq!(layout.dimension(), 5 * slabs * fractions.len());
		for slab in 0..slabs {
			let start = dt * real(slab);
			let nodes = (0..layout.nodes_per_slab())
				.map(|node| layout.node(slab, node))
				.collect::<Result<Vec<_>, _>>()?;
			for ((node, fraction), weight) in nodes.iter().zip(&fractions).zip(&reference) {
				assert!((node.time() - (start + dt * fraction)).abs() < TOLERANCE);
				assert!((node.quadrature_weight() - 0.5 * dt * weight).abs() < TOLERANCE);
			}
			for degree in 0..=2 * fractions.len() - 3 {
				let quadrature = nodes
					.iter()
					.map(|node| node.quadrature_weight() * power(node.time(), degree))
					.sum::<f64>();
				let exact =
					(power(start + dt, degree + 1) - power(start, degree + 1)) / real(degree + 1);
				assert!(
					(quadrature - exact).abs() < TOLERANCE,
					"{order:?} degree {degree}: {quadrature} is not {exact}"
				);
			}
		}
		assert!(layout.node(slabs, 0).is_err());
		assert!(layout.node(0, fractions.len()).is_err());
	}
	Ok(())
}

#[test]
fn grid_admission_rejects_every_invalid_input() -> Result<(), CfdError> {
	assert_eq!(TemporalOrder::try_from(1)?, TemporalOrder::Dg1);
	assert_eq!(TemporalOrder::try_from(2)?, TemporalOrder::Dg2);
	for unsupported in [0, 3] {
		assert!(TemporalOrder::try_from(unsupported).is_err());
	}
	for order in ORDERS {
		for horizon in [f64::NAN, f64::INFINITY, 0., -0.1] {
			assert!(TemporalGrid::new(horizon, 1, order).is_err());
		}
		assert!(TemporalGrid::new(0.1, 0, order).is_err());
		// The smallest subnormal survives as a slab width but not as a quadrature weight.
		assert!(TemporalGrid::new(f64::from_bits(1), 1, order).is_err());
		// A third of the largest number rounds up, so three such slabs overflow.
		assert!(TemporalGrid::new(f64::MAX, 3, order).is_err());
		assert!(TemporalGrid::new(f64::MAX, 2, order).is_ok());
	}
	Ok(())
}

#[cfg(target_pointer_width = "64")]
#[test]
fn slab_counts_stay_exact_in_binary64() {
	for order in ORDERS {
		assert!(TemporalGrid::new(0.1, 1 << 53, order).is_ok());
		assert!(TemporalGrid::new(0.1, (1 << 53) + 1, order).is_err());
		// The slab width itself underflows.
		assert!(TemporalGrid::new(f64::MIN_POSITIVE, 1 << 53, order).is_err());
	}
}

#[test]
fn slab_stiffness_is_the_weak_derivative_with_an_upwind_first_trace() {
	// Lagrange basis on [0, 1] as monomial coefficients, lowest degree first.
	for (order, fractions, basis) in [
		(
			TemporalOrder::Dg1,
			vec![0., 1.],
			vec![vec![1., -1.], vec![0., 1.]],
		),
		(
			TemporalOrder::Dg2,
			vec![0., 0.5, 1.],
			vec![vec![1., -3., 2.], vec![0., 4., -4.], vec![0., -1., 2.]],
		),
	] {
		let stiffness = order.stiffness();
		assert_eq!(stiffness.len(), basis.len());
		for degree in 0..basis.len() {
			for (test, (row, function)) in stiffness.iter().zip(&basis).enumerate() {
				let applied = row
					.iter()
					.zip(&fractions)
					.map(|(k, fraction)| k * power(*fraction, degree))
					.sum::<f64>();
				// Exact integral of p' against the test function, for p = t^degree.
				let derivative = function
					.iter()
					.enumerate()
					.filter(|_| degree > 0)
					.map(|(j, c)| c * real(degree) / real(degree + j))
					.sum::<f64>();
				let upwind = if test == 0 { power(0., degree) } else { 0. };
				assert!(
					(applied - derivative - upwind).abs() < TOLERANCE,
					"{order:?} degree {degree} test function {test}"
				);
			}
		}
	}
}

#[test]
fn neighbouring_slabs_keep_two_one_sided_nodes_at_their_shared_time() -> Result<(), CfdError> {
	for order in ORDERS {
		let layout = layout(&TemporalGrid::new(2., 4, order)?, 3)?;
		let last = layout.nodes_per_slab() - 1;
		for slab in 0..3 {
			let left_of_boundary = layout.node(slab, last)?;
			let right_of_boundary = layout.node(slab + 1, 0)?;
			assert_eq!(
				left_of_boundary.time().to_bits(),
				right_of_boundary.time().to_bits()
			);
			assert_eq!(left_of_boundary.side(), TemporalNodeSide::SlabRight);
			assert_eq!(right_of_boundary.side(), TemporalNodeSide::SlabLeft);
			let (left, right) = (
				left_of_boundary.node_block(),
				right_of_boundary.node_block(),
			);
			assert_eq!((left.len(), right.len()), (3, 3));
			assert!(left.end <= right.start);
			for interior in 1..last {
				assert_eq!(
					layout.node(slab, interior)?.side(),
					TemporalNodeSide::Interior
				);
			}
		}
	}
	Ok(())
}

#[test]
fn every_history_index_locates_its_node_and_configuration_index() -> Result<(), CfdError> {
	for order in ORDERS {
		let layout = layout(&TemporalGrid::new(0.3, 3, order)?, 4)?;
		let mut expected = 0;
		for slab in 0..layout.slabs() {
			for node in 0..layout.nodes_per_slab() {
				for configuration in 0..4 {
					let (located, found) = layout.locate(expected)?;
					assert_eq!((located.slab(), located.node()), (slab, node));
					assert_eq!(found, configuration);
					assert_eq!(located.configuration_index(expected), Some(configuration));
					assert_eq!(
						layout.node(slab, node)?.configuration_index(expected),
						Some(configuration)
					);
					assert!(located.contains(expected));
					expected += 1;
				}
			}
		}
		assert_eq!(expected, layout.dimension());
		assert!(layout.locate(layout.dimension()).is_err());
		let middle = layout.node(1, 0)?;
		for outside in [middle.node_block().start - 1, middle.node_block().end] {
			assert!(!middle.contains(outside));
			assert_eq!(middle.configuration_index(outside), None);
		}
	}
	Ok(())
}

#[test]
fn final_node_is_the_right_end_of_the_last_slab() -> Result<(), CfdError> {
	for order in ORDERS {
		let layout = layout(&TemporalGrid::new(0.3, 7, order)?, 4)?;
		let node = layout.final_node();
		assert_eq!(node, layout.node(6, layout.nodes_per_slab() - 1)?);
		assert_eq!(node.time().to_bits(), (layout.dt() * 7.).to_bits());
		assert_eq!(node.side(), TemporalNodeSide::SlabRight);
		assert_eq!(node.node_block().end, layout.dimension());
	}
	Ok(())
}

#[test]
fn values_returns_the_node_block_of_a_whole_history_only() -> Result<(), CfdError> {
	for order in ORDERS {
		let layout = layout(&TemporalGrid::new(0.3, 2, order)?, 3)?;
		let mut history = (0..layout.dimension()).collect::<Vec<_>>();
		assert_eq!(layout.node(0, 1)?.values(&history)?, &[3, 4, 5]);
		let end = layout.dimension();
		assert_eq!(
			layout.final_node().values(&history)?,
			&[end - 3, end - 2, end - 1]
		);
		history.push(end);
		assert!(layout.node(0, 1)?.values(&history).is_err());
		history.truncate(end - 1);
		assert!(layout.node(0, 1)?.values(&history).is_err());
	}
	Ok(())
}

#[test]
fn interpolation_weights_are_one_sided_exact_and_admitted() -> Result<(), CfdError> {
	for order in ORDERS {
		let layout = layout(&TemporalGrid::new(1.2, 3, order)?, 2)?;
		let slab = 1;
		let nodes = (0..layout.nodes_per_slab())
			.map(|node| layout.node(slab, node))
			.collect::<Result<Vec<_>, _>>()?;
		for (selected, node) in nodes.iter().enumerate() {
			let fraction = real(selected) / real(order.degree());
			let weights = layout.interpolation(slab, fraction)?;
			for (index, weight) in weights.weights().iter().enumerate() {
				let delta = if index == selected { 1. } else { 0. };
				assert!((weight - delta).abs() < f64::MIN_POSITIVE);
			}
			assert_eq!(weights.time().to_bits(), node.time().to_bits());
			assert_eq!(weights.side(), node.side());
		}
		for fraction in [0., 0.1, 0.25, 0.7, 1.] {
			let weights = layout.interpolation(slab, fraction)?;
			assert_eq!(weights.layout(), layout);
			assert_eq!(weights.slab(), slab);
			assert_eq!(weights.fraction().to_bits(), fraction.to_bits());
			assert_eq!(weights.weights().len(), nodes.len());
			let time = 0.4 * (1. + fraction);
			assert!((weights.time() - time).abs() < TOLERANCE);
			for degree in 0..nodes.len() {
				let interpolated = weights
					.weights()
					.iter()
					.zip(&nodes)
					.map(|(weight, node)| weight * power(node.time(), degree))
					.sum::<f64>();
				assert!((interpolated - power(weights.time(), degree)).abs() < TOLERANCE);
			}
			let norm = weights
				.weights()
				.iter()
				.fold(0_f64, |norm, w| norm.hypot(*w));
			assert!(weights.norm_upper_bound() >= norm);
			assert!(weights.norm_upper_bound() < norm + TOLERANCE);
		}
		let interior = layout.interpolation(slab, 0.5)?;
		assert_eq!(interior.side(), TemporalNodeSide::Interior);
		for fraction in [f64::NAN, -0.01, 1.01] {
			assert!(layout.interpolation(slab, fraction).is_err());
		}
		assert!(layout.interpolation(3, 0.5).is_err());
	}
	Ok(())
}

#[test]
fn agreement_words_identify_the_whole_layout() -> Result<(), CfdError> {
	let base = layout(&TemporalGrid::new(0.3, 2, TemporalOrder::Dg1)?, 6)?;
	let same = layout(&TemporalGrid::new(0.3, 2, TemporalOrder::Dg1)?, 6)?;
	assert_eq!(base, same);
	assert_eq!(base.words(), same.words());
	for (horizon, slabs, order, configuration) in [
		(0.4, 2, TemporalOrder::Dg1, 6),
		(0.3, 3, TemporalOrder::Dg1, 6),
		(0.3, 2, TemporalOrder::Dg2, 6),
		(0.3, 2, TemporalOrder::Dg1, 7),
		// The same history dimension, from a different grid.
		(0.3, 2, TemporalOrder::Dg2, 4),
		(0.3, 3, TemporalOrder::Dg1, 4),
	] {
		let other = layout(&TemporalGrid::new(horizon, slabs, order)?, configuration)?;
		assert_ne!(base, other);
		assert_ne!(base.words(), other.words());
	}
	Ok(())
}

#[test]
fn histories_reject_an_empty_or_overflowing_layout() -> Result<(), CfdError> {
	for order in ORDERS {
		let grid = TemporalGrid::new(0.1, 2, order)?;
		for configuration in [0, usize::MAX / 2] {
			assert!(layout(&grid, configuration).is_err());
			assert!(
				HistorySystem::assemble_dynamics(
					&Zero(configuration),
					&[],
					&grid,
					SparseLimits::default()
				)
				.is_err()
			);
		}
	}
	Ok(())
}

#[test]
fn stored_and_streamed_histories_of_one_grid_share_one_layout() -> Result<(), CfdError> {
	for order in ORDERS {
		let grid = TemporalGrid::new(0.3, 3, order)?;
		let dynamics = Zero(4);
		let stored = HistorySystem::assemble_dynamics(
			&dynamics,
			&[Complex64::new(1., 0.); 4],
			&grid,
			SparseLimits::default(),
		)?;
		let streamed =
			TemporalHistoryRecipe::new(&dynamics, &grid, HistoryStreamLimits::default())?;
		assert_eq!(stored.layout(), streamed.layout());
		assert_eq!(stored.layout().dimension(), stored.operator().rows());
		assert_eq!(stored.layout().dimension(), streamed.dimension());
	}
	Ok(())
}
