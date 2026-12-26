//! Optional certified candidate stages for verified structured SSA.
mod common;
#[cfg(test)]
mod linear;
mod synthesis;
#[cfg(feature = "workers")]
mod zx;

pub use common::{
	StructuredExactCertificate, StructuredRotationCertificate, StructuredSkippedCandidate,
	StructuredSynthesisReport, StructuredWorkerError, StructuredZxReport,
};

#[cfg(test)]
mod tests {
	use super::super::exact::Wire;
	use super::common::{as_sequence, lower};
	use super::synthesis::trace_count;
	use googletest::prelude::*;
	use quest_math::{Gate as M, Limits, Operation, Sequence};

	#[gtest]
	fn deterministic_trace_proves_loops_calls_and_rejects_observation_or_exhaustion()
	-> googletest::Result<()> {
		for (source, expected) in [
			(
				"gate turn q { rz(0.17) q; } qubit q; int n=0; while(n<3){pow(2) @ turn q; n+=1;}",
				Some(6),
			),
			(
				"qubit q; for int i in [0:1] { for int j in [0:2] { rx(0.2) q; } }",
				Some(6),
			),
			("qubit q; h q; barrier q; rz(0.17) q;", Some(1)),
			("qubit q; bit b=measure q; rz(0.17) q;", None),
			("qubit q; reset q; rz(0.17) q;", None),
			("qubit q; input bool choice; if(choice){rz(0.17) q;}", None),
			("qubit q; while(true){rz(0.17) q;}", None),
		] {
			let verified =
				crate::Program::<crate::Constructed>::parse(source, "trace.qasm")?.verify()?;
			expect_eq!(trace_count(verified.ssa(), &[], 1_000), expected);
			let limits = quest_language::semantic::CompileLimits::default();
			let linear = verified.ssa().clone().into_linear(limits)?.verify(limits)?;
			expect_eq!(super::linear::trace_count(&linear, &[], 1_000), expected);
		}
		Ok(())
	}

	#[gtest]
	fn scalar_word_lowering_preserves_signed_control_phase_exactly() -> googletest::Result<()> {
		let verified = crate::Program::<crate::Constructed>::parse(
			"qubit a; qubit b; qubit c;",
			"scalar.qasm",
		)?
		.verify()?;
		let wires = verified
			.ssa()
			.slots()
			.iter()
			.map(|slot| Wire {
				slot: slot.id,
				index: 0,
			})
			.collect::<Vec<_>>();
		for controls in [
			vec![],
			vec![
				quest_math::Control {
					qubit: 0,
					positive: false,
				},
				quest_math::Control {
					qubit: 2,
					positive: true,
				},
			],
		] {
			let sequence = Sequence {
				qubits: 3,
				operations: vec![Operation {
					gate: M::W,
					targets: vec![],
					controls,
				}],
			};
			let lowered = lower(&sequence, &wires, None, Limits::default())?;
			expect_eq!(lowered.len(), 6);
			let reconstructed = as_sequence(&lowered, &wires).expect("exact lowering");
			quest_math::verify_exact(&reconstructed, &sequence, Limits::default())?;
			expect_true!(
				quest_math::verify_exact(
					&reconstructed,
					&Sequence {
						qubits: 3,
						operations: vec![]
					},
					Limits::default()
				)
				.is_err()
			);
		}
		Ok(())
	}
}
