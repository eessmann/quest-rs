#![allow(
	clippy::arithmetic_side_effects,
	clippy::indexing_slicing,
	reason = "Small independent whole-unitary references"
)]
mod portfolio_support;
use quest_qsp::{PhaseSequence, WxSymmetric};
use quest_qsvt::encoding::{OperandLayout, ProjectedEncoding};
use quest_qsvt::matching::MatchingEncoding;
use quest_qsvt::materialize::materialize_program;
use quest_qsvt::replay::{ReplayEncoding, ReplayTransform, TransformSchedule};
use quest_qsvt::structured::{ShiftRegister, StructuredStencilEncoding, TensorShiftEncoding};
use quest_qsvt::transform::TransformBuilder;
use quest_qsvt::{Complex64, NumericalPolicy};

fn shift(width: usize, offset: usize) -> quest_qsvt::Result<TensorShiftEncoding> {
	TensorShiftEncoding::new(
		width,
		vec![ShiftRegister::new(0, width, offset)?],
		NumericalPolicy::default(),
	)
}

// A one-bit cyclic shift is a single X, so each source query is visible
// in the gate stream independently of the semantic step count.
#[googletest::gtest]
fn both_response_states_share_every_source_query() -> googletest::Result<()> {
	use quest_qsvt::replay::TransformStep;
	let policy = NumericalPolicy::default();
	let source = shift(1, 1)?;
	for degree in (0..=9).chain([50, 51]) {
		let schedule = TransformSchedule::from_parts(
			source.descriptor()?,
			vec![0.1; degree + 1],
			0.0,
			policy,
		)?;
		let transform = ReplayTransform::from_schedule(source.clone(), schedule, policy)?;
		for adjoint in [false, true] {
			let mut queries = 0;
			let mut rotations = 0;
			transform
				.schedule()
				.visit_steps::<quest_qsvt::Error>(adjoint, |step| {
					match step {
						TransformStep::Oracle { .. } => queries += 1,
						TransformStep::Projector { .. } => rotations += 1,
						_ => {}
					}
					Ok(())
				})?;
			googletest::expect_eq!(queries, degree);
			googletest::expect_eq!(rotations, degree + 1);
			let mut shifts = 0;
			transform.visit_gates(adjoint, |gate| {
				if gate.target == Some(0) {
					googletest::expect_eq!(gate.control_mask, 0);
					shifts += 1;
				}
				Ok(())
			})?;
			googletest::expect_eq!(shifts, degree);
		}
	}
	Ok(())
}

#[googletest::gtest]
fn standard_dense_queries_match_the_schedule_by_orientation() -> googletest::Result<()> {
	use quest_qsvt::replay::TransformStep;
	let policy = NumericalPolicy::default();
	let source = shift(2, 1)?;
	let encoding = source.projected_encoding(policy)?;
	for degree in (0..=9).chain([50, 51]) {
		let sequence = PhaseSequence::<WxSymmetric>::builder(vec![0.1; degree + 1]).build()?;
		let schedule =
			TransformSchedule::from_phase_sequence(source.descriptor()?, sequence.clone(), policy)?;
		let mut scheduled = Vec::new();
		schedule.visit_steps::<quest_qsvt::Error>(false, |step| {
			if let TransformStep::Oracle { adjoint } = step {
				scheduled.push(adjoint);
			}
			Ok(())
		})?;
		let dense = TransformBuilder::new()
			.encoding(encoding.clone())
			.standard(sequence)
			.build()?;
		let mut retained = Vec::new();
		for instruction in dense.main().instructions() {
			if let quest_compile::Operation::Oracle {
				fragment, controls, ..
			} = instruction.operation()
			{
				googletest::expect_true!(controls.is_empty());
				retained.push(fragment.is_adjoint());
			}
		}
		let counts = dense.query_counts();
		googletest::expect_eq!(scheduled.len(), degree);
		googletest::expect_eq!(retained, scheduled);
		googletest::expect_eq!(counts.source_forward, degree.div_ceil(2));
		googletest::expect_eq!(counts.source_adjoint, degree / 2);
		googletest::expect_eq!(counts.retained_oracle_calls, retained.len());
	}
	Ok(())
}

fn stencil() -> quest_qsvt::Result<StructuredStencilEncoding> {
	StructuredStencilEncoding::new(
		1,
		vec![
			(Complex64::new(0.3, 0.4), shift(1, 1)?),
			(Complex64::new(-0.8, 0.1), shift(1, 0)?),
		],
		NumericalPolicy::default(),
	)
}
fn matching() -> quest_qsvt::Result<MatchingEncoding> {
	MatchingEncoding::from_sparse(
		&quest_numerics::SparseMatrix::from_triplets(
			2,
			3,
			quest_numerics::SparseFormat::Csr,
			vec![
				(0, 1, Complex64::new(0.3, 0.2)),
				(1, 0, Complex64::new(-0.7, 0.1)),
				(1, 2, Complex64::new(0.1, 0.0)),
			],
			quest_numerics::SparseLimits::default(),
		)?,
		NumericalPolicy::default(),
	)
}
fn odd_and_even_phases() -> quest_qsvt::Result<[PhaseSequence<WxSymmetric>; 2]> {
	Ok([
		PhaseSequence::builder(vec![0.17, -0.23, -0.23, 0.17]).build()?,
		PhaseSequence::builder(vec![0.21, -0.3, 0.21]).build()?,
	])
}
fn wave(count: usize) -> Vec<Complex64> {
	(0..count)
		.map(|i| {
			let x = f64::from(u32::try_from(i).unwrap_or(0));
			Complex64::new((0.17 * x).sin(), (0.13 * x).cos())
		})
		.collect()
}
fn reference_matches_whole_unitary<E: ReplayEncoding>(
	encoding: &E,
	projected: &ProjectedEncoding,
) -> googletest::Result<()> {
	let policy = NumericalPolicy::default();
	for sequence in odd_and_even_phases()? {
		let replay = ReplayTransform::new(encoding.clone(), sequence.clone(), policy)?;
		let width = encoding.descriptor()?.layout.num_qubits;
		let portable = TransformBuilder::new()
			.encoding(projected.clone())
			.operands(OperandLayout::new(
				width + 1,
				(0..width).collect(),
				width,
				None,
			)?)
			.standard(sequence)
			.build()?;
		let matrix = materialize_program(portable.main(), policy)?;
		let initial = wave(matrix.nrows());
		for adjoint in [false, true] {
			let mut actual = initial.clone();
			replay.apply_reference(&mut actual, adjoint, policy)?;
			for row in 0..actual.len() {
				let expected: Complex64 = (0..actual.len())
					.map(|col| {
						let value = if adjoint {
							matrix[(col, row)].conj()
						} else {
							matrix[(row, col)]
						};
						value * initial[col]
					})
					.sum();
				googletest::expect_true!((actual[row] - expected).norm() < 1e-11);
			}
		}
	}
	Ok(())
}

// Catches replacing general projectors/source references with matching-only conventions,
// incorrect phases on failed sectors, and reversing the product incorrectly.
#[googletest::gtest]
fn reference_matches_portable_whole_unitary_in_both_orientations() -> googletest::Result<()> {
	let policy = NumericalPolicy::default();
	let encoding = matching()?;
	reference_matches_whole_unitary(&encoding, &encoding.projected_encoding(policy)?)?;
	let encoding = stencil()?;
	reference_matches_whole_unitary(&encoding, &encoding.projected_encoding(policy)?)?;
	let encoding = shift(2, 1)?;
	reference_matches_whole_unitary(&encoding, &encoding.projected_encoding(policy)?)?;
	Ok(())
}

fn references_match_their_gates<E: ReplayEncoding>(encoding: &E) -> googletest::Result<()> {
	let policy = NumericalPolicy::default();
	let close = |actual: &[Complex64], expected: &[Complex64]| {
		googletest::expect_true!(
			actual
				.iter()
				.zip(expected)
				.all(|(a, b)| (*a - *b).norm() < 1e-11)
		);
	};
	let width = encoding.descriptor()?.layout.num_qubits;
	for adjoint in [false, true] {
		let mut block = wave(1 << width);
		let mut gates = block.clone();
		encoding.apply_reference(&mut block, adjoint, policy)?;
		encoding.visit_replay(adjoint, &mut |gate| {
			portfolio_support::apply(&mut gates, gate)
		})?;
		close(&block, &gates);
		for sequence in odd_and_even_phases()? {
			let transform = ReplayTransform::new(encoding.clone(), sequence, policy)?;
			let mut state = wave(2 << width);
			let mut gates = state.clone();
			transform.apply_reference(&mut state, adjoint, policy)?;
			transform.visit_gates(adjoint, |gate| portfolio_support::apply(&mut gates, gate))?;
			close(&state, &gates);
		}
	}
	Ok(())
}

// ADR-0002: the step-wise reference and the gate lowering check each other, over
// direct kernels, structured recipes and a source that keeps the trait's default.
#[googletest::gtest]
fn step_reference_agrees_with_gate_lowering_in_both_orientations() -> googletest::Result<()> {
	references_match_their_gates(&matching()?)?;
	references_match_their_gates(&stencil()?)?;
	references_match_their_gates(&shift(2, 1)?)?;
	references_match_their_gates(&RestrictedShift(shift(2, 1)?))
}

// Catches unconditional phases or H gates leaking across a signed outer control,
// wrong physical operand order, and loss of spectators.
#[googletest::gtest]
fn generic_transform_remaps_all_steps_and_signed_controls() -> googletest::Result<()> {
	let policy = NumericalPolicy::default();
	let encoding = shift(2, 1)?;
	let sequence = PhaseSequence::<WxSymmetric>::builder(vec![0.17, -0.23, -0.23, 0.17]).build()?;
	let replay = ReplayTransform::new(encoding.clone(), sequence.clone(), policy)?;
	let portable = TransformBuilder::new()
		.encoding(encoding.projected_encoding(policy)?)
		.operands(OperandLayout::new(3, vec![0, 1], 2, None)?)
		.standard(sequence)
		.build()?;
	let matrix = materialize_program(portable.main(), policy)?;
	let targets = [2, 0, 3]; // physical bit one is a spectator; bit four is control zero.
	let initial: Vec<_> = (0..32)
		.map(|i| {
			Complex64::new(
				f64::from(u32::try_from(i).unwrap_or(0)).cos(),
				f64::from(u32::try_from(i).unwrap_or(0)).sin(),
			)
		})
		.collect();
	for adjoint in [false, true] {
		let mut actual = initial.clone();
		replay.apply_mapped_reference(&mut actual, &targets, 16, 0, adjoint, policy)?;
		for row in 0..32 {
			let expected = if row & 16 != 0 {
				initial[row]
			} else {
				let local_row = targets.iter().enumerate().fold(0, |v, (local, physical)| {
					v | (((row >> physical) & 1) << local)
				});
				(0..8)
					.map(|col| {
						let physical_col = targets
							.iter()
							.enumerate()
							.fold(row & 0b1_0010, |v, (local, physical)| {
								v | (((col >> local) & 1) << physical)
							});
						let entry = if adjoint {
							matrix[(col, local_row)].conj()
						} else {
							matrix[(local_row, col)]
						};
						entry * initial[physical_col]
					})
					.sum()
			};
			googletest::expect_true!((actual[row] - expected).norm() < 1e-11);
		}
	}
	Ok(())
}

// Catches accepting phases prepared for a different source, layout, or whole unitary.
#[googletest::gtest]
fn schedules_reject_descriptor_mismatches_and_preserve_compact_large_spaces()
-> googletest::Result<()> {
	let policy = NumericalPolicy::default();
	let encoding = shift(2, 1)?;
	let descriptor = encoding.descriptor()?;
	for field in 0..3 {
		let mut mismatch = descriptor.clone();
		match field {
			0 => mismatch.source_identity ^= 1,
			1 => mismatch.construction_identity ^= 1,
			_ => {
				mismatch.layout.system_mask = 0;
				mismatch.layout.workspace_mask = 3;
			}
		}
		let schedule = TransformSchedule::from_parts(mismatch, vec![0.1, 0.2], 0.0, policy)?;
		googletest::expect_true!(
			ReplayTransform::from_schedule(encoding.clone(), schedule, policy).is_err()
		);
	}
	let large = shift(40, 19)?;
	let transform = ReplayTransform::new(
		large,
		PhaseSequence::<WxSymmetric>::builder(vec![0.1]).build()?,
		NumericalPolicy { max_bytes: 8192 },
	)?;
	googletest::expect_true!(transform.retained_bytes()? < 8192);
	let mut count = 0;
	transform.visit_gates(false, |_| {
		count += 1;
		Ok(())
	})?;
	googletest::expect_true!(count < 20);
	googletest::expect_true!(transform.apply_reference(&mut [], false, policy).is_err());
	Ok(())
}

#[derive(Clone, Debug)]
struct RestrictedShift(TensorShiftEncoding);
impl ReplayEncoding for RestrictedShift {
	fn descriptor(&self) -> quest_qsvt::Result<quest_qsvt::replay::EncodingDescriptor> {
		let mut result = self.0.descriptor()?;
		result.rows = 2;
		result.cols = 3;
		result.left.logical_range = 1..3;
		result.right.logical_range = 0..3;
		result.source_identity ^= 0xabc;
		Ok(result)
	}
	fn retained_bytes(&self) -> quest_qsvt::Result<usize> {
		self.0.retained_bytes()
	}
	fn apply_reference(
		&self,
		block: &mut [quest_qsvt::Complex64],
		adjoint: bool,
		policy: NumericalPolicy,
	) -> quest_qsvt::Result<()> {
		quest_qsvt::replay::replay_reference(self, block, adjoint, policy)
	}
	fn visit_replay(
		&self,
		adjoint: bool,
		visitor: &mut dyn FnMut(quest_qsvt::replay::ReplayGate) -> quest_qsvt::Result<()>,
	) -> quest_qsvt::Result<()> {
		self.0.visit_gates(adjoint, visitor)
	}
}

// Catches treating logical embedding order/ranges as flag-zero matching coordinates.
#[googletest::gtest]
fn external_source_with_rectangular_offset_projectors_drives_shared_schedule()
-> googletest::Result<()> {
	let policy = NumericalPolicy::default();
	let encoding = RestrictedShift(shift(2, 1)?);
	let descriptor = encoding.descriptor()?;
	let projected = quest_qsvt::encoding::EncodingBuilder::new()
		.oracle(encoding.replay_oracle(policy)?)
		.left(
			descriptor
				.left
				.logical_space::<quest_qsvt::encoding::Left>(2, policy)?,
		)
		.right(
			descriptor
				.right
				.logical_space::<quest_qsvt::encoding::Right>(2, policy)?,
		)
		.normalization(descriptor.normalization)?
		.policy(policy)
		.unitarity_assumption(quest_qsvt::encoding::ExplicitUnitaryPremise::new(
			"Exact reversible modular shift",
		)?)
		.build()?;
	let sequence = PhaseSequence::<WxSymmetric>::builder(vec![0.17, -0.23, -0.23, 0.17]).build()?;
	let portable = TransformBuilder::new()
		.encoding(projected)
		.operands(OperandLayout::new(3, vec![0, 1], 2, None)?)
		.standard(sequence.clone())
		.build()?;
	let expected = materialize_program(portable.main(), policy)?;
	let replay = ReplayTransform::new(encoding, sequence, policy)?;
	let actual = quest_qsvt::materialize::materialize_oracle(&replay.to_oracle(policy)?, policy)?;
	for row in 0..8 {
		for col in 0..8 {
			googletest::expect_true!((actual[(row, col)] - expected[(row, col)]).norm() < 1e-11);
		}
	}
	Ok(())
}

fn reference_admits_oracle_scratch<E: ReplayEncoding>(encoding: E) -> googletest::Result<()> {
	let policy = NumericalPolicy::default();
	let half = 1_usize << encoding.descriptor()?.layout.num_qubits;
	let [sequence, _] = odd_and_even_phases()?;
	let transform = ReplayTransform::new(encoding, sequence, policy)?;
	let live = 3 * half * size_of::<Complex64>() + transform.retained_bytes()?;
	let initial = wave(2 * half);
	let mut state = initial.clone();
	googletest::expect_true!(matches!(
		transform.apply_reference(
			&mut state,
			false,
			NumericalPolicy {
				max_bytes: live - 1
			}
		),
		Err(quest_qsvt::Error::Budget(_))
	));
	googletest::expect_true!(state == initial);
	transform.apply_reference(&mut state, false, NumericalPolicy { max_bytes: live })?;
	googletest::expect_true!(state != initial);
	Ok(())
}

// Catches a direct oracle kernel running out of budget after earlier steps have
// already changed the state.
#[googletest::gtest]
fn reference_admission_covers_oracle_scratch_before_mutation() -> googletest::Result<()> {
	reference_admits_oracle_scratch(matching()?)?;
	reference_admits_oracle_scratch(shift(2, 1)?)?;
	reference_admits_oracle_scratch(quest_qsvt::portfolio::SparseAccessEncoding::new(
		&quest_numerics::SparseMatrix::from_triplets(
			1,
			2,
			quest_numerics::SparseFormat::Csr,
			vec![(0, 1, Complex64::new(0.3, 0.4))],
			quest_numerics::SparseLimits::default(),
		)?,
		2,
		quest_qsvt::portfolio::PortfolioLimits::default(),
	)?)
}

fn real(values: &[f64]) -> Vec<Complex64> {
	values.iter().map(|&x| Complex64::new(x, 0.0)).collect()
}

// Catches moving the matching inputs/outputs off index 2i, and reading an even
// response through rows or an odd one through columns.
#[googletest::gtest]
fn matching_success_sector_keeps_index_two_i_with_columns_in_and_parity_out()
-> googletest::Result<()> {
	let policy = NumericalPolicy::default();
	let descriptor = matching()?.descriptor()?;
	let count = 2 << descriptor.layout.num_qubits;
	let even = TransformSchedule::from_parts(descriptor.clone(), vec![0.1, 0.2, 0.1], 0.0, policy)?;
	let odd = TransformSchedule::from_parts(descriptor, vec![0.1, 0.2], 0.0, policy)?;
	let mut expected = real(&vec![0.0; count]);
	for (index, value) in [(0, 0.6), (4, -0.8)] {
		expected[index] = Complex64::new(value, 0.0);
	}
	for schedule in [&even, &odd] {
		let (state, norm) = schedule.input_state(&real(&[3.0, 0.0, -4.0]), policy)?;
		googletest::expect_eq!(norm, 5.0);
		googletest::expect_eq!(state, expected);
	}
	let labels: Vec<_> = (0..count)
		.map(|i| Complex64::new(f64::from(u32::try_from(i).unwrap_or(0)), 0.0))
		.collect();
	googletest::expect_eq!(even.success_amplitudes(&labels)?, real(&[0.0, 2.0, 4.0]));
	googletest::expect_eq!(odd.success_amplitudes(&labels)?, real(&[0.0, 2.0]));
	Ok(())
}

// Catches reading a success sector without its projector's offset range or with
// the wrong side: B = [[1,0,0],[0,1,0]] sends the third input into failure.
#[googletest::gtest]
fn rectangular_offset_projectors_round_trip_through_right_and_left() -> googletest::Result<()> {
	let policy = NumericalPolicy::default();
	let encoding = RestrictedShift(shift(2, 1)?);
	let input = real(&[3.0, 4.0, 12.0]);
	let normalized: Vec<_> = input.iter().map(|z| z / 13.0).collect();
	// Imaginary Wx response sin(pi/2) = 1 at degree zero, and p(x) = x at degree one.
	for (phases, expected) in [
		(vec![std::f64::consts::FRAC_PI_2], &normalized[..]),
		(vec![std::f64::consts::FRAC_PI_4; 2], &normalized[..2]),
	] {
		let transform = ReplayTransform::new(
			encoding.clone(),
			PhaseSequence::<WxSymmetric>::builder(phases).build()?,
			policy,
		)?;
		let (mut state, norm) = transform.schedule().input_state(&input, policy)?;
		googletest::expect_eq!(norm, 13.0);
		googletest::expect_eq!(state[..3], normalized[..]);
		googletest::expect_eq!(state[3..], real(&[0.0; 5])[..]);
		transform.apply_reference(&mut state, false, policy)?;
		let output = transform.schedule().success_amplitudes(&state)?;
		googletest::expect_eq!(output.len(), expected.len());
		for (actual, expected) in output.iter().zip(expected) {
			googletest::expect_true!((actual - expected).norm() < 1e-12);
		}
	}
	Ok(())
}

// Catches allocating before admission and accepting inputs or states of another shape.
#[googletest::gtest]
fn success_sector_helpers_reject_wrong_shapes_norms_and_budgets() -> googletest::Result<()> {
	let policy = NumericalPolicy::default();
	let descriptor = matching()?.descriptor()?;
	let count: usize = 2 << descriptor.layout.num_qubits;
	let schedule = TransformSchedule::from_parts(descriptor, vec![0.1, 0.2], 0.0, policy)?;
	let input = real(&[3.0, 0.0, -4.0]);
	let live = count * size_of::<Complex64>() + schedule.retained_bytes()?;
	googletest::expect_true!(
		schedule
			.input_state(&input, NumericalPolicy { max_bytes: live })
			.is_ok()
	);
	googletest::expect_true!(matches!(
		schedule.input_state(
			&input,
			NumericalPolicy {
				max_bytes: live - 1
			}
		),
		Err(quest_qsvt::Error::Budget(_))
	));
	for rejected in [
		real(&[1.0, 0.0]),
		real(&[0.0; 3]),
		real(&[f64::NAN, 0.0, 0.0]),
		real(&[f64::MAX; 3]),
	] {
		googletest::expect_true!(schedule.input_state(&rejected, policy).is_err());
	}
	googletest::expect_true!(schedule.success_amplitudes(&input).is_err());
	Ok(())
}

// Catches accepting descriptor promises inconsistent with clean initialization,
// and mutation before physical operand/storage admission.
#[googletest::gtest]
fn owning_contract_checks_clean_workspace_and_admission_before_mutation() -> googletest::Result<()>
{
	let policy = NumericalPolicy::default();
	let source =
		StructuredStencilEncoding::new(1, vec![(Complex64::new(0.3, 0.4), shift(1, 1)?)], policy)?;
	let mut descriptor = source.descriptor()?;
	descriptor.layout.clean_workspace_value = 1;
	googletest::expect_true!(descriptor.validate().is_err());
	let transform = ReplayTransform::new(
		shift(2, 1)?,
		PhaseSequence::<WxSymmetric>::builder(vec![0.1]).build()?,
		policy,
	)?;
	let initial = vec![Complex64::new(0.3, -0.2); 16];
	let mut state = initial.clone();
	googletest::expect_true!(
		transform
			.apply_mapped_reference(&mut state, &[0, 0, 2], 8, 0, false, policy)
			.is_err()
	);
	googletest::expect_true!(state == initial);
	googletest::expect_true!(
		transform
			.apply_mapped_reference(
				&mut state,
				&[0, 1, 2],
				8,
				0,
				false,
				NumericalPolicy { max_bytes: 1 }
			)
			.is_err()
	);
	googletest::expect_true!(state == initial);
	let mut retained = Vec::with_capacity(1024);
	retained.extend([0.1, 0.2]);
	googletest::expect_true!(
		TransformSchedule::from_parts(
			shift(2, 1)?.descriptor()?,
			retained,
			0.0,
			NumericalPolicy { max_bytes: 4096 }
		)
		.is_err()
	);
	let mut visited = 0;
	googletest::expect_true!(
		transform
			.visit_gates(false, |_| {
				visited += 1;
				Err(quest_qsvt::Error::Budget("visitor stopped"))
			})
			.is_err()
	);
	googletest::expect_true!(visited == 1);
	Ok(())
}

// Catches overflowing 2*angle when lowering a finite compact projector phase.
#[googletest::gtest]
fn finite_large_projector_phases_do_not_overflow_during_lowering() -> googletest::Result<()> {
	let policy = NumericalPolicy::default();
	let source = shift(2, 1)?;
	let schedule =
		TransformSchedule::from_parts(source.descriptor()?, vec![f64::MAX], 0.0, policy)?;
	let transform = ReplayTransform::from_schedule(source, schedule, policy)?;
	let mut state = vec![Complex64::new(0.0, 0.0); 8];
	state[0] = Complex64::new(1.0, 0.0);
	transform.apply_reference(&mut state, false, policy)?;
	googletest::expect_true!((state[0] - Complex64::new(f64::MAX.cos(), 0.0)).norm() < 1e-12);
	googletest::expect_true!((state[4] - Complex64::new(0.0, f64::MAX.sin())).norm() < 1e-12);
	Ok(())
}

// Catches using term ordering (a unitary construction choice) as operator identity.
#[googletest::gtest]
fn stencil_operator_identity_is_separate_from_color_order_construction() -> googletest::Result<()> {
	let policy = NumericalPolicy::default();
	let first = (Complex64::new(0.3, 0.4), shift(2, 1)?);
	let second = (Complex64::new(-0.8, 0.1), shift(2, 3)?);
	let a = StructuredStencilEncoding::new(2, vec![first.clone(), second.clone()], policy)?;
	let b = StructuredStencilEncoding::new(2, vec![second, first], policy)?;
	let left = a.descriptor()?;
	let right = b.descriptor()?;
	googletest::expect_true!(left.source_identity == right.source_identity);
	googletest::expect_true!(left.construction_identity != right.construction_identity);
	let schedule = TransformSchedule::from_parts(left, vec![0.1, 0.2], 0.0, policy)?;
	googletest::expect_true!(ReplayTransform::from_schedule(b, schedule, policy).is_err());
	Ok(())
}

// Catches charging logical phase length when the owning import retains much more capacity.
#[googletest::gtest]
fn conversion_admission_charges_owned_phase_capacity_for_shift_and_matching()
-> googletest::Result<()> {
	let policy = NumericalPolicy { max_bytes: 8192 };
	let shift_source = shift(2, 1)?;
	let matching_source = matching()?;
	let small = PhaseSequence::<WxSymmetric>::builder(vec![0.2, 0.2]).build()?;
	googletest::expect_true!(
		ReplayTransform::new(shift_source.clone(), small.clone(), policy).is_ok()
	);
	googletest::expect_true!(ReplayTransform::new(matching_source.clone(), small, policy).is_ok());
	let mut oversized = Vec::with_capacity(131_072);
	oversized.extend([0.2, 0.2]);
	let retained = PhaseSequence::<WxSymmetric>::builder(oversized).build()?;
	googletest::expect_true!(matches!(
		ReplayTransform::new(shift_source, retained.clone(), policy),
		Err(quest_qsvt::Error::Budget(_))
	));
	googletest::expect_true!(matches!(
		ReplayTransform::new(matching_source, retained, policy),
		Err(quest_qsvt::Error::Budget(_))
	));
	Ok(())
}
