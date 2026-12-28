use super::materialize_oracle;
use crate::{Complex64 as C, NumericalPolicy};
use googletest::prelude::*;
use quest_compile::{Angle, Control, ControlState, Gate, QuantumRegionBuilder, Routine, Unitary};
use quest_compile::{Numerical, NumericalOperator, language::semantic::CompileLimits};
use std::ops::{Add, Mul, Neg, Sub};

#[gtest]
fn controlled_phase_and_adjoint_keep_every_basis_column() -> Result<()> {
	let mut body = QuantumRegionBuilder::new(2, 0)?;
	let q0 = body.qubit(0)?;
	let q1 = body.qubit(1)?;
	body.gate(Gate::H, &[q0], &[])?;
	body.gate(Gate::X, &[q1], &[Control::new(q0, ControlState::One)])?;
	body.global_phase(
		Angle::radians(0.37)?,
		&[Control::new(q1, ControlState::Zero)],
	)?;
	let oracle =
		Routine::<Unitary>::from_bound(&body.finish()?.bind(&[])?, CompileLimits::default())?;
	let forward = materialize_oracle(&oracle, NumericalPolicy::default())?;
	let adjoint = materialize_oracle(&oracle.adjoint(), NumericalPolicy::default())?;
	for col in 0..4 {
		for row in 0..4 {
			let expected = if row >> 1 == (col >> 1) ^ (row & 1) {
				let sign = if row & col & 1 == 0 { 1.0 } else { -1.0 };
				C::from_polar(
					std::f64::consts::FRAC_1_SQRT_2.copysign(sign),
					if row < 2 { 0.37 } else { 0.0 },
				)
			} else {
				C::default()
			};
			expect_that!(forward[(row, col)].sub(expected).norm(), lt(1e-14));
			expect_that!(adjoint[(col, row)].sub(expected.conj()).norm(), lt(1e-14));
		}
	}
	Ok(())
}

#[gtest]
fn controlled_nested_matrices_preserve_every_sector() -> Result<()> {
	use proptest::{
		prelude::*,
		test_runner::{Config, RngAlgorithm, TestRng, TestRunner},
	};
	let policy = NumericalPolicy::default();
	let mut body = QuantumRegionBuilder::new(1, 0)?;
	let q = body.qubit(0)?;
	body.gate(Gate::H, &[q], &[])?;
	let h = Routine::<Unitary>::from_bound(&body.finish()?.bind(&[])?, CompileLimits::default())?;
	let a = C::new(1.000_000_1, 0.);
	let b = C::new(0., 1.);
	let op = NumericalOperator::from_view(
		faer::mat![[C::default(), a], [b, C::default()]].as_ref(),
		policy.matrix_policy(),
	)?;
	let mut body = QuantumRegionBuilder::new(1, 0)?;
	body.numerical(op, &[body.qubit(0)?], &[])?;
	let m = Routine::<Numerical>::from_bound(
		&body.finish()?.bind(&[])?,
		1e-6,
		policy.matrix_policy(),
		CompileLimits::default(),
	)?;
	let conjugate = m.conjugated_by(&h, CompileLimits::default())?;
	let mut runner = TestRunner::new_with_rng(
		Config {
			cases: 36,
			failure_persistence: None,
			..Config::default()
		},
		TestRng::from_seed(RngAlgorithm::ChaCha, &[214; 32]),
	);
	runner.run(
		&(0_usize..4, any::<bool>(), any::<bool>(), -3.0..3.0),
		|(reps, adj, positive, t)| {
			let mut body =
				QuantumRegionBuilder::new(1, 0).map_err(|e| TestCaseError::fail(e.to_string()))?;
			let make = || -> std::result::Result<_, Box<dyn std::error::Error>> {
				body.global_phase(Angle::radians(t)?, &[])?;
				body.gate(Gate::X, &[body.qubit(0)?], &[])?;
				let phase = Routine::<Unitary>::from_bound(
					&body.finish()?.bind(&[])?,
					CompileLimits::default(),
				)?;
				let (zero, one) = (ControlState::Zero, ControlState::One);
				let signs = if positive { [one, zero] } else { [zero, one] };
				let source = conjugate
					.select(&phase, CompileLimits::default())?
					.controlled(&signs, CompileLimits::default())?
					.repeat(reps)?;
				Ok(if adj { source.adjoint() } else { source })
			};
			let source = make().map_err(|e| TestCaseError::fail(e.to_string()))?;
			let actual = materialize_oracle(&source, policy)
				.map_err(|e| TestCaseError::fail(e.to_string()))?;
			// H M H from the two columns. Iterate the resulting two-term
			// recurrence independently of how materialization powers matrices.
			let plus = b.add(a).mul(0.5);
			let minus = b.sub(a).mul(0.5);
			for col in 0..16 {
				let mut x = C::from(f64::from(col & 1 == 0));
				let mut y = C::from(f64::from(col & 1 != 0));
				if col >> 2 == if positive { 1 } else { 2 } {
					for _ in 0..reps {
						(x, y) = if col & 2 == 0 {
							(
								plus.mul(x).add(minus.mul(y)),
								minus.neg().mul(x).sub(plus.mul(y)),
							)
						} else {
							let p = C::from_polar(1., t);
							(p.mul(y), p.mul(x))
						};
					}
				}
				for row in 0..16 {
					let want = if row >> 1 != col >> 1 {
						C::default()
					} else if row & 1 == 0 {
						x
					} else {
						y
					};
					let got = if adj {
						actual[(col, row)].conj()
					} else {
						actual[(row, col)]
					};
					// Three powers of two-dimensional factors, under 40
					// rounded real operations on each path, with unit-size entries.
					prop_assert!(
						got.sub(want).norm() < 1e-14,
						"row {row}, column {col}, {got:?} vs {want:?}"
					);
				}
			}
			Ok(())
		},
	)?;
	Ok(())
}

#[gtest]
fn finite_gate_definitions_include_the_openqasm_u_phase_and_a_fence() -> Result<()> {
	let policy = NumericalPolicy::default();
	let a = Angle::radians(0.31)?;
	// Check each primitive against the independent finite matrix.
	for gate in [
		Gate::Id,
		Gate::Sx,
		Gate::Y,
		Gate::H,
		Gate::Sxdg,
		Gate::Z,
		Gate::S,
		Gate::T,
		Gate::Sdg,
		Gate::Tdg,
		Gate::Ry(a.clone()),
		Gate::Rx(a.clone()),
		Gate::Rz(a.clone()),
		Gate::Phase(a.clone()),
		Gate::U {
			theta: a,
			phi: Angle::radians(-0.97)?,
			lambda: Angle::radians(1.4)?,
		},
		Gate::Swap,
	] {
		let mut b = QuantumRegionBuilder::new(2, 0)?;
		let q = [b.qubit(1)?, b.qubit(0)?];
		let wires = if matches!(gate, Gate::Swap) {
			&q[..]
		} else {
			std::slice::from_ref(&q[0])
		};
		b.gate(gate, wires, &[])?;
		b.barrier(&q)?;
		let program = b.finish()?.bind(&[])?;
		let checked = Routine::<Unitary>::from_bound(&program, CompileLimits::default())?;
		let expected = crate::materialize::materialize_program(&program, policy)?;
		let actual = materialize_oracle(&checked, policy)?;
		for row in 0..4 {
			for col in 0..4 {
				expect_that!(
					actual[(row, col)].sub(expected[(row, col)]).norm(),
					lt(1e-14)
				);
			}
		}
	}
	Ok(())
}

fn source_gate(text: &'static str) -> Result<Routine<Unitary>> {
	use quest_compile::language::{SourceId, SourceSnapshot, qasm, semantic::template::Files};
	let source = SourceSnapshot::new(SourceId::new(1), "source", text);
	let parsed =
		qasm::parse(source, &mut qasm::NoIncludes, qasm::ImportLimits::default()).or_fail()?;
	let (files, limits) = Files::new(parsed.sources().clone(), vec![], CompileLimits::default())?;
	let syntax =
		qasm::admit_template(parsed.expanded().clone(), files.sources(), limits).or_fail()?;
	let invocation = syntax.invoke(
		&quest_compile::language::ssa::Captures::default(),
		&[],
		&files,
	)?;
	let id = invocation
		.verified()
		.program()
		.routines
		.iter()
		.find(|row| row.name == "root")
		.or_fail()?
		.id;
	Ok(invocation.routine(id)?)
}

#[gtest]
fn shared_source_calls_apply_distinct_angles_and_wire_permutations() -> Result<()> {
	let source = source_gate(
		"gate child(t) a,b { cx a,b; gphase(1.0/t); }
		gate root a,b { child(2.0) b,a; inv @ child(4.0) a,b; }
		qubit[2] q; root q[0],q[1];",
	)?;
	let actual = materialize_oracle(&source, NumericalPolicy::default())?;
	for col in 0..4 {
		let low = (col & 1) ^ (col >> 1);
		let high = (col >> 1) ^ low;
		for row in 0..4 {
			let want = if row == (low | high << 1) {
				C::from_polar(1., 0.25)
			} else {
				C::default()
			};
			expect_that!(actual[(row, col)].sub(want).norm(), lt(1e-14));
		}
	}
	Ok(())
}

#[gtest]
fn remapped_bound_invocation_keeps_each_exact_argument() -> Result<()> {
	use quest_compile::language::routine::inspect;
	let mut body = QuantumRegionBuilder::new(1, 0)?;
	let t = Angle::parameter(body.parameter("t")?)?;
	body.global_phase(t.added(&Angle::pi(1, 4)?)?, &[])?;
	body.gate(Gate::X, &[body.qubit(0)?], &[])?;
	let source = Routine::<Unitary>::from_region(&body.finish()?, CompileLimits::default())?
		.controlled(&[ControlState::One], CompileLimits::default())?
		.adjoint();
	let mut caller = QuantumRegionBuilder::new(3, 0)?;
	let name = caller.parameter("alpha")?;
	let wires = [caller.qubit(2)?, caller.qubit(0)?];
	let control = Control::new(caller.qubit(1)?, ControlState::Zero);
	let region = caller.finish()?;
	let first = inspect::bind(
		&region,
		source,
		&wires,
		&[control],
		&[Angle::parameter(name)?],
		&[(name, 0.75)],
	)?;
	let next = inspect::rebind(&region, first.symbolic(), &[(name, -1.5)])?;
	for (call, alpha) in [(&first, 0.75), (&next, -1.5)] {
		let mut actual = faer::Mat::<C>::identity(8, 8);
		super::apply_call(call, &mut actual, NumericalPolicy::default())?;
		for col in 0..8 {
			let (target, value) = if col & 3 == 1 {
				(
					col ^ 4,
					C::from_polar(1., (-std::f64::consts::FRAC_PI_4).sub(alpha)),
				)
			} else {
				(col, C::from(1.))
			};
			for row in 0..8 {
				let want = if row == target { value } else { C::default() };
				expect_that!(actual[(row, col)].sub(want).norm(), lt(1e-14));
			}
		}
	}
	Ok(())
}

#[gtest]
fn zero_and_adjoint_still_check_nested_failures_in_source_order() -> Result<()> {
	use quest_compile::language::classical::ValueError;
	let policy = NumericalPolicy::default();
	let text = "gate child(t) a { h a; rz(1.0/t) a; }
		gate root a { child(1.0) a; child(0.0) a; barrier a; }
		qubit q; root q;";
	let source = source_gate(text)?;
	for count in [0, 1, 1_000_000] {
		let error = materialize_oracle(&source.adjoint().repeat(count)?, policy)
			.err()
			.or_fail()?;
		expect_true!(matches!(
			error,
			super::Failure::Scalar {cause:ValueError::DivisionByZero,span:Some(span)} if Some(span.range().start)==text.find("1.0/t")
		));
	}
	let barrier = source_gate("gate root a { barrier a; } qubit q; root q;")?;
	let error = materialize_oracle(&barrier.repeat(0)?, policy)
		.err()
		.or_fail()?;
	expect_true!(matches!(
		error,
		super::Failure::Model(crate::Error::Encoding("barrier inside unitary gate"))
	));
	let collision = source_gate("gate root a { barrier a,a; } qubit q; root q;")?;
	let error = materialize_oracle(&collision, policy).err().or_fail()?;
	expect_true!(matches!(
		error,
		super::Failure::Model(crate::Error::Circuit(
			quest_compile::Error::DuplicateOperand
		))
	));
	let bounds = source_gate(
		"gate sub(t) a { barrier a,a,a[int(t)]; } gate root a { sub(1.0) a; } qubit q; root q;",
	)?;
	let error = materialize_oracle(&bounds, policy).err().or_fail()?;
	expect_true!(matches!(
		error,
		super::Failure::Scalar {
			cause: ValueError::Index {
				index: 1,
				length: 1
			},
			span: Some(_)
		}
	));
	Ok(())
}

#[gtest]
fn each_scalar_capture_keeps_its_own_radians() -> Result<()> {
	use quest_compile::language::{
		SourceId, SourceMap, SourceSnapshot,
		classical::{FloatWidth, ScalarValue},
		qasm,
		semantic::template::Files,
		ssa::Captures,
		syntax::{self, ParseLimits, TokenKind},
	};
	let source = SourceSnapshot::new(
		SourceId::new(1),
		"angle",
		"gate root a { gphase(0.125); } qubit q; root q;",
	);
	let mut tokens = syntax::lex(&source, ParseLimits::default())?;
	let literal = tokens
		.iter_mut()
		.find(|t| matches!(t.kind, TokenKind::Number(_)))
		.or_fail()?;
	literal.kind = TokenKind::Capture(0);
	let (files, limits) = Files::new(
		SourceMap::try_from(vec![source])?,
		vec![],
		CompileLimits::default(),
	)?;
	let template = qasm::admit_template(
		syntax::parse_tokens(&tokens, ParseLimits::default())?,
		files.sources(),
		limits,
	)
	.or_fail()?;
	for theta in [0.125, -0.5] {
		let bank = Captures {
			scalars: std::sync::Arc::from([ScalarValue::floating(FloatWidth::F64, theta)?]),
			..Captures::default()
		};
		let checked = template.invoke(&bank, &[], &files)?;
		let id = checked
			.verified()
			.program()
			.routines
			.iter()
			.find(|r| r.name == "root")
			.or_fail()?
			.id;
		let handle = checked.routine::<Unitary>(id)?;
		let matrix = materialize_oracle(&handle, NumericalPolicy::default())?;
		for row in 0..2 {
			for col in 0..2 {
				let want = if row == col {
					C::from_polar(1., theta)
				} else {
					C::default()
				};
				expect_that!(matrix[(row, col)].sub(want).norm(), lt(1e-14));
			}
		}
	}
	Ok(())
}

#[gtest]
fn repeated_bindings_fit_the_same_limit_and_phase_work_stays_bounded() -> Result<()> {
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	builder.gate(Gate::X, &[builder.qubit(0)?], &[])?;
	let source =
		Routine::<Unitary>::from_bound(&builder.finish()?.bind(&[])?, CompileLimits::default())?;
	let fit = (1..=8192)
		.find(|&max_bytes| materialize_oracle(&source, NumericalPolicy { max_bytes }).is_ok())
		.or_fail()?;
	for (count, target) in [(1, 1), (1_000_000, 0)] {
		let source = source.repeat(count)?;
		let matrix = materialize_oracle(&source, NumericalPolicy { max_bytes: fit })?;
		expect_eq!(matrix[(target, 0)], C::from(1.));
		expect_true!(
			materialize_oracle(
				&source,
				NumericalPolicy {
					max_bytes: fit.saturating_sub(1)
				}
			)
			.is_err()
		);
	}
	// Six padded columns of buffers by themselves do not cover live frames.
	expect_true!(fit > size_of::<[C; 6 * 2 * 4]>());
	let mut body = QuantumRegionBuilder::new(1, 0)?;
	for _ in 0..200 {
		body.global_phase(Angle::radians(0.)?, &[])?;
	}
	let phases =
		Routine::<Unitary>::from_bound(&body.finish()?.bind(&[])?, CompileLimits::default())?;
	expect_true!(matches!(
		materialize_oracle(&phases, NumericalPolicy { max_bytes: 8192 }),
		Err(super::Failure::Model(crate::Error::Budget(_)))
	));
	Ok(())
}

#[gtest]
fn zero_power_does_not_multiply_inactive_matrices() -> Result<()> {
	let policy = NumericalPolicy::default();
	let op = NumericalOperator::from_view(
		faer::mat![[C::from(1e40), C::default()], [C::default(), C::from(1e40)]].as_ref(),
		policy.matrix_policy(),
	)?;
	let mut body = QuantumRegionBuilder::new(1, 0)?;
	for _ in 0..10 {
		body.numerical(op.clone(), &[body.qubit(0)?], &[])?;
	}
	let source = Routine::<Numerical>::from_bound(
		&body.finish()?.bind(&[])?,
		1e81,
		policy.matrix_policy(),
		CompileLimits::default(),
	)?;
	let matrix = materialize_oracle(&source.repeat(0)?, policy)?;
	for row in 0..2 {
		for col in 0..2 {
			expect_eq!(matrix[(row, col)], C::from(f64::from(row == col)));
		}
	}
	Ok(())
}

#[gtest]
fn intrinsic_controls_precede_the_target() -> Result<()> {
	let source = source_gate(
		"gate root a,b,c { cy a,b; cz b,c; ccx a,c,b; }
		qubit[3] q; root q[0],q[1],q[2];",
	)?;
	let actual = materialize_oracle(&source, NumericalPolicy::default())?;
	for col in 0..8 {
		let mut row = col;
		let mut value = C::from(1.);
		if col & 1 != 0 {
			value = if col & 2 == 0 { C::i() } else { C::i().neg() };
			row ^= 2;
		}
		if row & 6 == 6 {
			value = value.neg();
		}
		if row & 5 == 5 {
			row ^= 2;
		}
		for index in 0..8 {
			let want = if index == row { value } else { C::default() };
			expect_eq!(actual[(index, col)], want);
		}
	}
	Ok(())
}

#[gtest]
fn active_matrix_power_rejects_nonfinite_entries() -> Result<()> {
	let policy = NumericalPolicy::default();
	let op = NumericalOperator::from_view(
		faer::mat![[C::from(2.), C::default()], [C::default(), C::from(2.)]].as_ref(),
		policy.matrix_policy(),
	)?;
	let mut builder = QuantumRegionBuilder::new(1, 0)?;
	builder.numerical(op, &[builder.qubit(0)?], &[])?;
	let source = Routine::<Numerical>::from_bound(
		&builder.finish()?.bind(&[])?,
		10.,
		policy.matrix_policy(),
		CompileLimits::default(),
	)?;
	expect_true!(matches!(
		materialize_oracle(&source.repeat(1024)?, policy),
		Err(super::Failure::Model(crate::Error::NonFinite))
	));
	Ok(())
}
