//! Supplied matrices exercised through both consuming public passes.
use super::{reference::scalar_run_instructions, runner, worst_column_instructions};
use googletest::{Result, prelude::*};
use num_complex::Complex64 as C;
use proptest::prelude::*;
use quest_compile::*;
use std::num::NonZeroU32;

fn run_passes(
	input: &BoundRegion,
	width: usize,
) -> quest_compile::Result<[(Vec<Instruction>, usize); 2]> {
	let (portable, report) = input.clone().fuse(FusionOptions {
		max_qubits: width,
		..FusionOptions::default()
	})?;
	let qubits = input.num_qubits();
	// Make a forecast dispatch reduction to win even on a four-wire expansion.
	let target = OptimizationTarget::once(
		DeploymentSnapshot::new(
			DeploymentKind::StateVector,
			qubits,
			false,
			false,
			false,
			0,
			1,
			1 << qubits,
		)?,
		CostProfile::NativeV2(NativeWeights {
			dispatch: NonZeroU32::new(128).ok_or(Error::InvalidId)?,
			..NativeWeights::default()
		}),
	)?;
	let options = TargetOptions::default_for(target).with_terminal(TerminalOptions::new(
		64,
		width,
		32,
		1024 * 1024,
		64 * 1024 * 1024,
	)?);
	let terminal = input
		.clone()
		.optimize_for_with(options)
		.map_err(|err| match err {
			CompilerError::Semantic(e) => e,
			_ => Error::Unsupported("terminal optimization failed"),
		})?;
	let count = usize::from(terminal.is_fused());
	Ok([
		(portable.instructions().to_vec(), report.rewrites.len()),
		(terminal.instructions().to_vec(), count),
	])
}

#[gtest]
fn both_passes_build_the_identity_with_full_phase_for_two_x_gates() -> Result<()> {
	for controlled in [false, true] {
		// Two realizations and one product overlap. Only the product survives.
		let mut b = QuantumRegionBuilder::with_limits(
			2,
			0,
			ProgramLimits {
				max_matrix_bytes: 384,
				..ProgramLimits::default()
			},
		)?;
		let q = b.qubit(0)?;
		let control = Control::new(b.qubit(1)?, ControlState::Zero);
		let controls = controlled.then_some(control);
		let first = b.gate(Gate::X, &[q], controls.as_slice())?;
		let second = b.gate(Gate::X, &[q], controls.as_slice())?;
		b.depend(first, second)?;
		let input = b.finish()?.bind(&[])?;
		for (instructions, products) in run_passes(&input, 2)? {
			verify_eq!(products, 1)?;
			let [product] = instructions.as_slice() else {
				return fail!("expected one compiler product");
			};
			let Operation::Numerical {
				matrix,
				targets,
				controls: retained,
			} = product.operation()
			else {
				return fail!("expected a numerical product");
			};
			verify_eq!(matrix.bytes(), 128)?;
			verify_eq!(targets.as_ref(), &[q])?;
			verify_eq!(retained.as_ref(), controls.as_slice())?;
			let (error, column) =
				worst_column_instructions(2, input.instructions(), &instructions)?;
			expect_eq!(error, 0.0, "column {column}");
		}
	}
	Ok(())
}

#[gtest]
fn changing_only_the_product_control_sign_invalidates_the_contraction() -> Result<()> {
	let mut b = QuantumRegionBuilder::new(2, 0)?;
	let (q, c) = (b.qubit(0)?, b.qubit(1)?);
	let negative = [Control::new(c, ControlState::Zero)];
	let x = b.gate(Gate::X, &[q], &negative)?;
	let z = b.gate(Gate::Z, &[q], &negative)?;
	let source = b.finish()?.bind(&[])?;
	let (fused, report) = source.clone().fuse(FusionOptions::default())?;
	verify_eq!(report.rewrites.len(), 1)?;
	let mut forged = fused.instructions().to_vec();
	let [product] = forged.as_mut_slice() else {
		return fail!("expected one product");
	};
	let Operation::Numerical { controls, .. } = &mut product.operation else {
		return fail!("expected a numerical product");
	};
	verify_eq!(controls.as_ref(), &negative)?;
	*controls = [Control::new(c, ControlState::One)].into();
	let result = VerifiedFusionOrder::verify(
		&source,
		&[x, z],
		forged,
		fused.dependencies().to_vec(),
		report.provenance,
	);
	verify_that!(result, err(anything()))
}

#[gtest]
fn swapping_only_the_product_targets_invalidates_the_contraction() -> Result<()> {
	let mut b = QuantumRegionBuilder::new(2, 0)?;
	let x = b.gate(Gate::X, &[b.qubit(0)?], &[])?;
	let z = b.gate(Gate::Z, &[b.qubit(1)?], &[])?;
	let source = b.finish()?.bind(&[])?;
	let (fused, report) = source.clone().fuse(FusionOptions::default())?;
	verify_eq!(report.rewrites.len(), 1)?;
	let (error, column) =
		worst_column_instructions(2, source.instructions(), fused.instructions())?;
	expect_eq!(error, 0.0, "column {column}");

	let mut forged = fused.instructions().to_vec();
	let [product] = forged.as_mut_slice() else {
		return fail!("expected one product");
	};
	let Operation::Numerical { targets, .. } = &mut product.operation else {
		return fail!("expected a matrix product");
	};
	std::sync::Arc::make_mut(targets).reverse();

	let (zero, one) = (C::default(), C::from(1.0));
	let initial = vec![one, zero, zero, zero];
	verify_eq!(
		scalar_run_instructions(source.instructions(), initial.clone())?,
		vec![zero, one, zero, zero]
	)?;
	verify_eq!(
		scalar_run_instructions(&forged, initial)?,
		vec![zero, zero, one, zero]
	)?;
	let result = VerifiedFusionOrder::verify(
		&source,
		&[x, z],
		forged,
		fused.dependencies().to_vec(),
		report.provenance,
	);
	verify_that!(result, err(anything()))
}

#[gtest]
fn a_late_control_sign_change_embeds_the_shared_control_after_the_accumulated_targets() -> Result<()>
{
	let mut b = QuantumRegionBuilder::new(4, 0)?;
	let (q0, q1, q2, q3) = (b.qubit(0)?, b.qubit(1)?, b.qubit(2)?, b.qubit(3)?);
	let negative = [Control::new(q2, ControlState::Zero)];
	let x = b.gate(Gate::X, &[q0], &negative)?;
	let z = b.gate(Gate::Z, &[q1], &negative)?;
	let y = b.gate(Gate::Y, &[q3], &[Control::new(q2, ControlState::One)])?;
	b.depend(x, z)?;
	b.depend(z, y)?;
	let input = b.finish()?.bind(&[])?;
	for (program, _) in run_passes(&input, 4)? {
		let [product] = program.as_slice() else {
			return fail!("expected one product of all three gates");
		};
		let operands = product.operation().operands();
		expect_eq!(operands.targets(), &[q0, q1, q2, q3]);
		expect_true!(operands.controls().is_empty());
		let (error, column) = worst_column_instructions(4, input.instructions(), &program)?;
		expect_eq!(error, 0.0, "column {column}");
	}
	Ok(())
}

// Bounded dyadic entries give exact products. The fixtures have
// asymmetric complex off-diagonal entries.
fn asymmetric(x: i8, y: i8) -> quest_compile::Result<NumericalOperator> {
	Ok(NumericalOperator::from_view(
		faer::Mat::from_fn(4, 4, |r, c| match (r, c) {
			(2, 0) => C::new(f64::from(x) / 4.0, 0.5),
			(0, 1) => C::new(0.25, f64::from(y) / 4.0),
			(1, 3) => C::new(1.0, -0.5),
			(3, 2) => C::new(-0.5, 0.25),
			(0, 0) => C::new(2.0, 0.0),
			_ => C::default(),
		}),
		MatrixPolicy::default(),
	)?)
}

#[gtest]
fn both_passes_preserve_permuted_matrices_and_every_control_sector() {
	let cases = (proptest::array::uniform4(-8i8..=8), any::<bool>());
	let result = runner().run(&cases, |([x, y, u, v], reverse)| {
		for profile in 0..3 {
			let mut b = QuantumRegionBuilder::new(4, 0)?;
			let (a, c) = if reverse {
				(b.qubit(0)?, b.qubit(2)?)
			} else {
				(b.qubit(2)?, b.qubit(0)?)
			};
			let q1 = b.qubit(1)?;
			let q3 = b.qubit(3)?;
			let zero = Control::new(q1, ControlState::Zero);
			let one = Control::new(q3, ControlState::One);
			let first = b.numerical(asymmetric(x, y)?, &[a, c], &[one, zero])?;
			let (targets, other) = match profile {
				0 => ([c, a], one),
				1 => ([c, a], Control::new(q3, ControlState::Zero)),
				_ => ([c, q3], Control::new(a, ControlState::One)),
			};
			let last = b.numerical(asymmetric(u, v)?, &targets, &[zero, other])?;
			b.depend(first, last)?;
			let input = b.finish()?.bind(&[])?;
			for (program, count) in run_passes(&input, 3)? {
				prop_assert_eq!(count, 0);
				prop_assert_eq!(program.len(), 2);
			}
			let original = input.clone().plan()?;
			for (program, count) in run_passes(&input, 4)? {
				prop_assert_eq!(count, 1);
				let [product] = program.as_slice() else {
					return Err(TestCaseError::fail("expected one accepted product"));
				};
				let operands = product.operation().operands();
				if profile == 0 {
					prop_assert_eq!(operands.targets(), &[a, c]);
					prop_assert_eq!(operands.controls(), &[zero, one]);
				} else {
					prop_assert_eq!(operands.targets(), &[a, c, q1, q3]);
					prop_assert!(operands.controls().is_empty());
				}
				let (error, column) = worst_column_instructions(
					original.num_qubits(),
					original.instructions(),
					&program,
				)?;
				prop_assert!(
					error <= 0.0,
					"profile {profile} column {column} error {error}"
				);
			}
		}
		Ok(())
	});
	expect_true!(result.is_ok(), "{result:?}");
}

#[gtest]
fn controlled_scalar_phase_and_scale_keep_the_inactive_subspace_unchanged() -> Result<()> {
	let mut b = QuantumRegionBuilder::new(1, 0)?;
	let negative = [Control::new(b.qubit(0)?, ControlState::Zero)];
	for value in [C::new(0.0, 1.0), C::new(2.0, 0.0)] {
		let matrix = NumericalOperator::from_view(
			faer::Mat::from_fn(1, 1, |_, _| value),
			MatrixPolicy::default(),
		)?;
		b.numerical(matrix, &[], &negative)?;
	}
	let input = b.finish()?.bind(&[])?;
	let original = input.clone().plan()?;
	for (program, count) in run_passes(&input, 1)? {
		expect_eq!(count, 1);
		let [product] = program.as_slice() else {
			return fail!("expected one conditional scalar");
		};
		let Operation::Numerical {
			matrix,
			targets,
			controls,
		} = product.operation()
		else {
			return fail!("expected a matrix product");
		};
		expect_true!(targets.is_empty());
		expect_eq!(controls.as_ref(), &negative);
		expect_eq!(matrix.view()[(0, 0)], C::new(0.0, 2.0));
		let (error, column) =
			worst_column_instructions(original.num_qubits(), original.instructions(), &program)?;
		expect_eq!(error, 0.0, "column {column}");
	}
	Ok(())
}

#[gtest]
fn products_of_admitted_input_matrices_need_their_own_unitary_check() -> Result<()> {
	let mut b = QuantumRegionBuilder::new(1, 0)?;
	let policy = MatrixPolicy::default();
	let x = NumericalOperator::from_view(
		faer::Mat::from_fn(2, 2, |r, c| C::new(f64::from(r != c), 0.0)),
		policy,
	)?
	.admit_unitary(1e-12, policy, 1024)?;
	let q = b.qubit(0)?;
	b.numerical(x.clone(), &[q], &[])?;
	b.numerical(x, &[q], &[])?;
	let input = b.finish()?.bind(&[])?;
	for (program, count) in run_passes(&input, 1)? {
		expect_eq!(count, 1);
		let [product] = program.as_slice() else {
			return fail!("expected a single product");
		};
		let Operation::Numerical { matrix, .. } = product.operation() else {
			return fail!("expected a matrix product");
		};
		expect_true!(matrix.unitary_evidence().is_none());
	}
	Ok(())
}
