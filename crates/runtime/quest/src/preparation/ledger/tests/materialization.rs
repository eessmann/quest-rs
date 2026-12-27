//! Check returned ids and estimated bytes against the native handles they select.

use super::*;
use crate::{QubitCount, execution::NativeMatrix};
use std::collections::BTreeSet;

/// `QuEST` 4.3's storage for one dense matrix: flat elements, row pointers, flags,
/// and on a GPU a device copy of the elements.
#[expect(
	clippy::arithmetic_side_effects,
	reason = "Layouts of the fixtures' one- and two-qubit handles cannot overflow"
)]
const fn comp_matr(qubits: usize, gpu: bool) -> usize {
	let rows = 1 << qubits;
	let elements = rows * rows * 16;
	elements + rows * 8 + 64 + if gpu { elements } else { 0 }
}
#[expect(
	clippy::arithmetic_side_effects,
	reason = "Layouts of the fixtures' one- and two-qubit handles cannot overflow"
)]
const fn diag_matr(qubits: usize, gpu: bool) -> usize {
	let elements = (1 << qubits) * 16;
	elements + 64 + if gpu { elements } else { 0 }
}
/// Operators, each with row pointers, plus the superoperator and its device copy.
#[expect(
	clippy::arithmetic_side_effects,
	reason = "Layouts of the fixtures' one- and two-qubit handles cannot overflow"
)]
const fn kraus_map(qubits: usize, operators: usize, gpu: bool) -> usize {
	let rows = 1 << qubits;
	let superop = rows * rows;
	let elements = superop * superop * 16;
	operators * (rows * rows * 16 + rows * 8 + 8)
		+ elements
		+ superop * 8
		+ 64
		+ if gpu { elements } else { 0 }
}
#[expect(
	clippy::arithmetic_side_effects,
	reason = "Layouts of the fixtures' one- and two-qubit handles cannot overflow"
)]
fn layout(handle: &NativeMatrix, gpu: bool) -> usize {
	match handle {
		NativeMatrix::Dense { qubits, .. } => 2 * comp_matr(*qubits, gpu),
		NativeMatrix::UnitaryDense { target_count, .. } => 2 * comp_matr(*target_count, gpu),
		NativeMatrix::Diagonal { qubits, .. } => 2 * diag_matr(*qubits, gpu),
	}
}
/// What one walk of random requests got back, by the key of each request. A key seen
/// again must return the id it returned before.
#[derive(Default)]
pub struct ReturnedIds {
	matrices: BTreeMap<(usize, Vec<bool>), MatrixId>,
	channels: BTreeMap<usize, ChannelId>,
	reset: Option<ResetId>,
	oracles: BTreeMap<usize, (OracleId, BTreeSet<Vec<bool>>)>,
}
impl ReturnedIds {
	pub(crate) fn matrix(
		&mut self,
		index: usize,
		profile: Vec<bool>,
		id: MatrixId,
	) -> std::result::Result<(), TestCaseError> {
		let first = *self.matrices.entry((index, profile)).or_insert(id);
		proptest::prop_assert_eq!(first, id);
		Ok(())
	}
	pub(crate) fn channel(
		&mut self,
		index: usize,
		id: ChannelId,
	) -> std::result::Result<(), TestCaseError> {
		let first = *self.channels.entry(index).or_insert(id);
		proptest::prop_assert_eq!(first, id);
		Ok(())
	}
	pub(crate) const fn reset(&mut self, id: ResetId) {
		self.reset = Some(id);
	}
	/// One body per fragment, whatever profile reaches it.
	pub(crate) fn oracle(
		&mut self,
		index: usize,
		profile: Vec<bool>,
		id: OracleId,
	) -> std::result::Result<(), TestCaseError> {
		let (first, profiles) = self
			.oracles
			.entry(index)
			.or_insert_with(|| (id, BTreeSet::new()));
		proptest::prop_assert_eq!(*first, id);
		profiles.insert(profile);
		Ok(())
	}
	/// Admit and materialize what was walked, then hold the pools to the estimate and
	/// to these ids.
	pub(crate) fn check(
		&self,
		requests: Requests<'_>,
		fixtures: &Fixtures,
		environment: &Environment,
		gpu: bool,
	) -> std::result::Result<(), TestCaseError> {
		let admitted = requests.admit().map_err(fail)?;
		proptest::prop_assert_eq!(admitted.requires_density(), !self.channels.is_empty());
		let estimate = admitted.estimate().clone();
		let mut pools = admitted.materialize().map_err(fail)?;
		self.check_deduplication(&estimate, &pools)?;
		self.check_layout(&estimate, &pools, fixtures, gpu)?;
		self.check_addresses(&mut pools, fixtures, environment)
	}
	/// Different keys have different ids, and each kind holds one handle per key.
	fn check_deduplication(
		&self,
		estimate: &Estimate,
		pools: &Pools,
	) -> std::result::Result<(), TestCaseError> {
		let distinct = self.matrices.values().collect::<BTreeSet<_>>();
		proptest::prop_assert_eq!(distinct.len(), self.matrices.len());
		let distinct = self.channels.values().collect::<BTreeSet<_>>();
		proptest::prop_assert_eq!(distinct.len(), self.channels.len());
		let distinct = self.oracles.values().map(|(id, _)| id);
		proptest::prop_assert_eq!(distinct.collect::<BTreeSet<_>>().len(), self.oracles.len());
		proptest::prop_assert_eq!(
			estimate.kind(Kind::MatrixVariant).count,
			pools.matrix_variants()
		);
		// Oracle bodies request variants of their own.
		if self.oracles.is_empty() {
			proptest::prop_assert_eq!(pools.matrix_variants(), self.matrices.len());
			// Only fixture 3 has individual unitary evidence.
			let native = self
				.matrices
				.keys()
				.filter(|(index, _)| *index == 3)
				.count();
			let embedded = self
				.matrices
				.keys()
				.filter(|(index, _)| *index != 3)
				.count();
			proptest::prop_assert_eq!(
				pools.matrix_pairs(),
				embedded.saturating_add(usize::from(native > 0))
			);
		}
		proptest::prop_assert_eq!(estimate.kind(Kind::KrausChannel).count, self.channels.len());
		proptest::prop_assert_eq!(pools.channels.len(), self.channels.len());
		let resets = usize::from(self.reset.is_some());
		proptest::prop_assert_eq!(estimate.kind(Kind::ResetMap).count, resets);
		proptest::prop_assert_eq!(usize::from(pools.reset.is_some()), resets);
		Ok(())
	}
	/// Per kind, the estimate is at least the materialized handles' layout.
	fn check_layout(
		&self,
		estimate: &Estimate,
		pools: &Pools,
		fixtures: &Fixtures,
		gpu: bool,
	) -> std::result::Result<(), TestCaseError> {
		let matrices = pools
			.matrices
			.pairs
			.iter()
			.map(|handle| layout(handle, gpu))
			.chain(
				pools
					.matrices
					.profiles
					.iter()
					.map(|profile| size_of_val(profile.states.as_slice())),
			)
			.sum::<usize>();
		proptest::prop_assert!(estimate.kind(Kind::MatrixVariant).bytes >= matrices);
		let channels = self
			.channels
			.keys()
			.map(|&index| {
				let operators = fixtures.channel(index).operators().len();
				kraus_map(fixtures.channel_width(index), operators, gpu)
			})
			.sum::<usize>();
		proptest::prop_assert!(estimate.kind(Kind::KrausChannel).bytes >= channels);
		if self.reset.is_some() {
			proptest::prop_assert!(estimate.kind(Kind::ResetMap).bytes >= kraus_map(1, 2, gpu));
		}
		Ok(())
	}
	/// Each id addresses the resource for its key, observed by applying it.
	fn check_addresses(
		&self,
		pools: &mut Pools,
		fixtures: &Fixtures,
		environment: &Environment,
	) -> std::result::Result<(), TestCaseError> {
		let count = QubitCount::new(WIDTH).map_err(fail)?;
		let mut state = environment.state_vector(count).map_err(fail)?;
		for ((index, profile), id) in &self.matrices {
			// Under its own profile the matrix maps |0> to its first column. Under any
			// other it would leave the state alone.
			let matrix = fixtures.matrix(*index);
			let basis = prepare_controls(&mut state, profile, 0).map_err(fail)?;
			let wires = (0..matrix.num_qubits())
				.chain(FIRST_CONTROL..FIRST_CONTROL.saturating_add(profile.len()))
				.map(i32::try_from)
				.collect::<std::result::Result<Vec<_>, _>>()
				.map_err(fail)?;
			let handle = pools.matrix(*id).map_err(fail)?;
			execution::execute_matrix(handle, &mut state, &wires, false).map_err(fail)?;
			let amplitude = state.amplitude(basis).map_err(fail)?;
			let expected = matrix.view()[(0, 0)];
			proptest::prop_assert!(close(amplitude, expected));
		}
		for (&index, (id, profiles)) in &self.oracles {
			// From |010>: X moves all of it, H on qubit 0 keeps 1/sqrt(2), and the
			// nested call's control on qubit 2 is off.
			let expected = [0.0, std::f64::consts::FRAC_1_SQRT_2, 1.0][index];
			let targets = (0..fixtures.oracle(index).num_qubits()).collect::<Vec<_>>();
			for profile in profiles {
				let basis = prepare_controls(&mut state, profile, 0b010).map_err(fail)?;
				let controls = (FIRST_CONTROL..)
					.zip(profile)
					.map(|(qubit, &positive)| QuantumControl { qubit, positive })
					.collect::<Vec<_>>();
				pools
					.run_oracle(*id, &targets, &controls, false, &mut state)
					.map_err(fail)?;
				let amplitude = state.amplitude(basis).map_err(fail)?;
				proptest::prop_assert!(close(amplitude, Complex64::new(expected, 0.0)));
			}
		}
		let count = QubitCount::new(2).map_err(fail)?;
		let mut density = environment.density_matrix(count).map_err(fail)?;
		for (&index, id) in &self.channels {
			// The fixtures differ in width, and a native map takes only its own.
			let width = fixtures.channel_width(index);
			let map = pools.channel(*id).map_err(fail)?;
			quest_sys::mix_kraus_map(density.pin(), &[0, 1][..width], map).map_err(fail)?;
		}
		if let Some(id) = self.reset {
			density.init_zero().map_err(fail)?;
			density.x(0).map_err(fail)?;
			let map = pools.reset(id).map_err(fail)?;
			quest_sys::mix_kraus_map(density.pin(), &[0], map).map_err(fail)?;
			let ground = density.entry(0, 0).map_err(fail)?;
			proptest::prop_assert!(close(ground, Complex64::new(1.0, 0.0)));
		}
		Ok(())
	}
}
fn close(actual: Complex64, expected: Complex64) -> bool {
	std::ops::Sub::sub(actual, expected).norm() < 1e-12
}
/// The basis state `targets` with the controls set to `profile`; returns its index.
fn prepare_controls(
	state: &mut Register<'_, crate::StateVector>,
	profile: &[bool],
	targets: usize,
) -> crate::Result<usize> {
	state.init_zero()?;
	let basis = (FIRST_CONTROL..)
		.zip(profile)
		.filter(|(_, positive)| **positive)
		.fold(targets, |basis, (qubit, _)| basis | 1 << qubit);
	for qubit in (0..WIDTH).filter(|qubit| basis & 1 << qubit != 0) {
		state.x(qubit)?;
	}
	Ok(basis)
}
