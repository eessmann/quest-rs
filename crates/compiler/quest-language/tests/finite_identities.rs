//! Finite history carries records that a live program must resolve before use.
#![cfg(feature = "serde")]

use googletest::prelude::*;
use quest_language::{
	ParameterId,
	quantum::{
		BitId, Error, Gate, GateDefinitionId, OccurrenceId, QuantumRegionBuilder, QubitId,
		evidence::RecordedId,
	},
};
use serde_json::json;

#[gtest]
fn recorded_identities_require_the_allocating_builder_and_an_allocated_index() -> Result<()> {
	let mut builder = QuantumRegionBuilder::new(1, 1)?;
	let q = builder.qubit(0)?;
	let bit = builder.bit(0)?;
	let parameter = builder.parameter("theta")?;
	let occurrence = builder.gate(Gate::H, &[q], &[])?;
	let mut other = QuantumRegionBuilder::new(1, 1)?;
	let foreign_owner = other.qubit(0)?.owner();
	other.gate(Gate::X, &[other.qubit(0)?], &[])?;
	let gate = builder.define("x", other.finish()?.into_unitary()?)?;
	macro_rules! check {
		($id:ident, $kind:ty) => {{
			let read = |owner, index| {
				serde_json::from_value::<RecordedId<$kind>>(json!({"owner": owner, "index": index}))
			};
			expect_eq!(read(q.owner(), 0)?.resolve(&builder)?, $id);
			for invalid in [read(foreign_owner, 0)?, read(q.owner(), 1)?] {
				expect_true!(matches!(invalid.resolve(&builder), Err(Error::InvalidId)));
			}
		}};
	}
	check!(q, QubitId);
	check!(bit, BitId);
	check!(parameter, ParameterId);
	check!(gate, GateDefinitionId);
	check!(occurrence, OccurrenceId);
	Ok(())
}
