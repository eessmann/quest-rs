//! Keep a principal finite origin separate from regions embedded in another caller.
use crate::{BoundRegion, Constructed, LanguageError, ParameterId, Program, QuantumRegion};

impl Program<Constructed> {
	/// Admit a finite capability after discharging its original binding obligations.
	/// # Errors
	/// Rejects incomplete bindings and semantic/SSA admission failures.
	pub fn from_region(
		region: QuantumRegion,
		bindings: &[(ParameterId, f64)],
	) -> Result<Self, LanguageError> {
		Self::from_bound_region(region.bind(bindings)?)
	}
	/// Admit specialized finite operations without reconstructing source expressions.
	/// # Errors
	/// Rejects incompatible operand interfaces, captures, or SSA effects.
	pub fn from_bound_region(region: BoundRegion) -> Result<Self, LanguageError> {
		Ok(crate::ProgramBuilder::import_region(&region)?
			.finish()?
			.with_origin(region))
	}
}

impl crate::ProgramBuilder {
	#[cfg_attr(not(test), expect(dead_code, reason = "awaits consuming stage switch"))]
	pub(crate) fn checked_region(
		input: BoundRegion,
	) -> Result<(super::Invocation, super::WholeOrigin), LanguageError> {
		let (invocation, _) =
			Self::import_region(&input)?.into_invocation(super::CompileLimits::default())?;
		let snapshot = invocation.verified().snapshot();
		Ok((
			invocation,
			super::WholeOrigin {
				snapshot,
				input: input.into(),
			},
		))
	}
	fn import_region(region: &BoundRegion) -> Result<Self, LanguageError> {
		let mut builder = Self::new()?;
		let mut qubits = Vec::new();
		for q in 0..region.num_qubits() {
			qubits.push(builder.qubit(&format!("q{q}"), 1)?);
		}
		let mut bits = Vec::new();
		for c in 0..region.num_bits() {
			let zero = builder.bitstring::<1>("0")?;
			bits.push(builder.output(&format!("c{c}"), &zero)?);
		}
		builder.append_target_instructions(region.instructions(), &qubits, &bits)?;
		Ok(builder)
	}
}
