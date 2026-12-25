use googletest::{Result, prelude::*};
#[allow(unused_imports)]
use quest_compile::prelude::*;
use quest_compile::{language::GateKind, *};
use std::sync::Arc;

#[gtest]
fn checked_gate_adapter_uses_registry_arity_and_finite_parameters() -> Result<()> {
	use quest_compile::language::{
		gates::{Adjoint, Decomposition},
		vm::{GateRequest, QuantumControl},
	};

	for &kind in GateKind::ALL {
		let definition = kind.definition();
		let count = definition.parameter_count;
		// Distinct angles expose a swapped parameter in the adjoint of U.
		let parameters = &[0.25, -0.5, 0.75][..count];
		let targets = (0..definition.target_count).collect::<Vec<_>>();
		let controls = (definition.target_count..)
			.take(definition.intrinsic_controls)
			.map(|qubit| QuantumControl {
				qubit,
				positive: true,
			})
			.collect::<Vec<_>>();
		let action = |parameters: &[f64], inverse| {
			GateRequest {
				gate: kind,
				parameters,
				targets: &targets,
				controls: &controls,
				inverse,
			}
			.action()
		};
		for inverse in [false, true] {
			let (expected, angles) = match (inverse, definition.adjoint) {
				(true, Adjoint::Gate(other)) => (other, parameters.to_vec()),
				(true, Adjoint::Parameters(mapping)) => (
					kind,
					mapping
						.iter()
						.map(|transform| {
							let value = parameters[transform.input];
							if transform.negate { -value } else { value }
						})
						.collect(),
				),
				_ => (kind, parameters.to_vec()),
			};
			let base = match expected.definition().decomposition {
				Decomposition::Controlled { base, .. } => base,
				_ => expected,
			};
			match action(parameters, inverse)? {
				GateAction::Gate(gate) => {
					expect_eq!(gate.kind(), base);
					expect_eq!(gate.parameters().collect::<Vec<_>>(), angles);
				}
				GateAction::GlobalPhase(radians) => {
					expect_eq!(base, GateKind::GlobalPhase);
					expect_eq!(vec![radians], angles);
				}
			}
		}
		if kind == GateKind::GlobalPhase {
			expect_true!(BoundGate::from_kind(kind, parameters).is_err());
		} else {
			let gate = BoundGate::from_kind(kind, parameters)?;
			expect_eq!(
				gate.matrix(MatrixPolicy::default())?.num_qubits(),
				kind.definition().target_count
			);
		}
		let extra = vec![0.25; count.saturating_add(1)];
		expect_true!(BoundGate::from_kind(kind, &extra).is_err());
		expect_true!(matches!(
			action(&extra, false),
			Err(Error::ParameterArity { .. })
		));
		if count != 0 {
			let missing = &parameters[..count.saturating_sub(1)];
			expect_true!(BoundGate::from_kind(kind, missing).is_err());
			expect_true!(matches!(
				action(missing, true),
				Err(Error::ParameterArity { .. })
			));
			for invalid in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
				let invalid = vec![invalid; count];
				expect_true!(BoundGate::from_kind(kind, &invalid).is_err());
				expect_true!(matches!(action(&invalid, true), Err(Error::NonFinite)));
			}
		}
	}
	expect_eq!(BoundGate::from_kind(GateKind::Ccx, &[])?, BoundGate::X);
	expect_eq!(
		BoundGate::from_kind(GateKind::U, &[0.1, -0.2, 0.3])?,
		BoundGate::U {
			theta: 0.1,
			phi: -0.2,
			lambda: 0.3
		}
	);
	Ok(())
}

#[gtest]
fn sparse_region_plans_preserve_wire_counts_above_i32() -> Result<()> {
	let count = usize::try_from(i32::MAX)?
		.checked_add(1)
		.ok_or_else(|| std::io::Error::other("index overflow"))?;
	let limits = ProgramLimits {
		max_qubits: count,
		max_bits: count,
		..ProgramLimits::default()
	};
	for (qubits, bits) in [(count, 0), (1, count)] {
		let plan = QuantumRegionBuilder::with_limits(qubits, bits, limits)?
			.finish()?
			.bind(&[])?
			.plan()?;
		expect_eq!(plan.num_qubits(), qubits);
		expect_eq!(plan.num_bits(), bits);
		expect_true!(plan.instructions().is_empty());
	}
	Ok(())
}

#[gtest]
fn bindings_share_frozen_operands_without_merging_occurrences() -> Result<()> {
	let mut builder = QuantumRegionBuilder::new(3, 0)?;
	let targets = [builder.qubit(2)?];
	let controls = [Control::new(builder.qubit(0)?, ControlState::Zero)];
	let first = builder.gate(Gate::H, &targets, &controls)?;
	let second = builder.gate(Gate::H, &targets, &controls)?;
	let program = builder.finish()?;
	let left = program.clone().bind(&[])?;
	let right = program.bind(&[])?;
	expect_ne!(first, second);
	let (
		Operation::Gate {
			targets: lt,
			controls: lc,
			..
		},
		Operation::Gate {
			targets: rt,
			controls: rc,
			..
		},
	) = (
		left.instructions()[0].operation(),
		right.instructions()[0].operation(),
	)
	else {
		return fail!("expected two bound gates");
	};
	expect_true!(Arc::ptr_eq(lt, rt));
	expect_true!(Arc::ptr_eq(lc, rc));
	expect_eq!(
		left.instructions()[0]
			.operation()
			.qubits()
			.collect::<Vec<_>>(),
		vec![targets[0], controls[0].qubit()]
	);
	expect_ne!(
		left.instructions()[0].provenance(),
		left.instructions()[1].provenance()
	);
	Ok(())
}
