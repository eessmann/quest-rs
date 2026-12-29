//! Immutable named input binding over the checked executable graph.
pub(super) mod flat;
mod linear;
use super::{CompileLimits, Executable, Program, ScalarValue, Verified, artifact, ssa};
use crate::LanguageError;
use quest_language::vm::{ClassicalValue, RunInputs};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
/// Original typed input obligations and the values fixed by one consuming specialization.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InputSpecialization {
	pub input: ssa::SnapshotId,
	pub output: ssa::SnapshotId,
	pub bindings: Vec<InputBinding>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InputBinding {
	pub name: String,
	pub ty: ssa::Type,
	pub value: ClassicalValue,
}
impl InputSpecialization {
	pub(super) fn validate(&self) -> Result<(), LanguageError> {
		let mut names = std::collections::BTreeSet::new();
		for binding in &self.bindings {
			if !names.insert(&binding.name) || !binding.value.matches_type(&binding.ty) {
				return Err(LanguageError::Unsupported(
					"invalid immutable input evidence",
				));
			}
		}
		Ok(())
	}
}
// Every level emits its own array result type with the remaining
// dimensions. A singleton shape stores n(n + 1)/2 dimension words.
fn input_storage(ty: &ssa::Type) -> Option<usize> {
	let mut width = 1usize;
	let mut bytes = 0usize;
	if let ssa::Type::Array { dimensions, .. } = ty {
		for (index, &length) in dimensions.iter().enumerate() {
			let shape = dimensions
				.len()
				.checked_sub(index)?
				.checked_mul(size_of::<usize>())?;
			bytes = bytes.checked_add(width.checked_mul(1024usize.checked_add(shape)?)?)?;
			width = width.checked_mul(length)?;
		}
	}
	bytes.checked_add(width.checked_mul(1024)?)
}
fn static_scalar<'a>(
	place: &ssa::Place,
	bound: &'a BoundInputs<'_>,
	constants: &BTreeMap<ssa::ValueId, ScalarValue>,
) -> Option<&'a ScalarValue> {
	let (_, mut value) = *bound.get(&place.slot)?;
	for index in &place.indices {
		let ClassicalValue::Array(values) = value else {
			return None;
		};
		let i = constants.get(index)?.to_index(values.len()).ok()?;
		value = values.get(i)?;
	}
	if let ClassicalValue::Scalar(v) = value {
		Some(v)
	} else {
		None
	}
}
type BoundInputs<'a> = BTreeMap<ssa::SlotId, (ssa::Type, &'a ClassicalValue)>;

fn bindings<'a, R: Copy + Eq, B: Serialize>(
	entry: R,
	slots: &[ssa::Slot<R>],
	inputs: &'a RunInputs,
	complete: bool,
	working_bytes: usize,
	limits: CompileLimits,
	capture: fn(&str, &ssa::Type, &ClassicalValue) -> B,
) -> Result<(BoundInputs<'a>, Vec<B>, usize), LanguageError> {
	let mut bound = BTreeMap::new();
	let mut records = Vec::new();
	let mut extra = 0usize;
	let available = limits.storage_bytes.saturating_sub(working_bytes);
	for (name, value) in inputs.iter() {
		let slot = slots
			.iter()
			.find(|slot| {
				slot.region == entry && slot.interface == ssa::Interface::Input && slot.name == name
			})
			.ok_or(LanguageError::Unsupported(
				"unknown or already bound immutable input",
			))?;
		extra = extra
			.checked_add(
				input_storage(&slot.ty)
					.and_then(|n| n.checked_add(name.len()))
					.ok_or(LanguageError::Budget("immutable input storage"))?,
			)
			.filter(|bytes| *bytes <= available)
			.ok_or(LanguageError::Budget("immutable input storage"))?;
		if !value.matches_type(&slot.ty) {
			return Err(LanguageError::Unsupported("immutable input type or shape"));
		}
		let record = capture(name, &slot.ty, value);
		extra = extra
			.checked_add(
				artifact::evidence_storage(&record)
					.map_err(|_| LanguageError::Budget("immutable input evidence storage"))?,
			)
			.filter(|bytes| *bytes <= available)
			.ok_or(LanguageError::Budget("immutable input evidence storage"))?;
		bound.insert(slot.id, (slot.ty.clone(), value));
		records.push(record);
	}
	if complete
		&& slots.iter().any(|slot| {
			slot.region == entry
				&& slot.interface == ssa::Interface::Input
				&& !bound.contains_key(&slot.id)
		}) {
		return Err(LanguageError::Unsupported("missing immutable input"));
	}
	Ok((bound, records, extra))
}
impl Program<Verified> {
	/// Bind every remaining input interface once, retaining immutable source and binding obligations.
	/// # Errors
	/// Rejects missing, unknown, wrongly typed/shaped inputs and compilation storage exhaustion.
	pub fn specialize(self, inputs: &RunInputs) -> Result<Self, LanguageError> {
		self.specialize_inputs(inputs, true)
	}
	/// Explicit partial binding; input interfaces omitted by the caller remain dynamic.
	/// # Errors
	/// Rejects unknown or wrongly typed/shaped inputs and compilation storage exhaustion.
	pub fn specialize_partial(self, inputs: &RunInputs) -> Result<Self, LanguageError> {
		self.specialize_inputs(inputs, false)
	}
	fn specialize_inputs(self, inputs: &RunInputs, complete: bool) -> Result<Self, LanguageError> {
		let limits = CompileLimits::default();
		let retained_bytes = self.retained_bytes()?;
		let (mut result, record) = self.transform_ssa(|program| {
			linear::specialize_graph(program, inputs, complete, retained_bytes, limits)
		})?;
		let after = record.output;
		result.state.specializations.push(record);
		result
			.state
			.provenance
			.reanchor_after_transition(crate::OptimizerSnapshot::Structured(after));
		result.refresh_evidence()?;
		if result.retained_bytes()? > limits.storage_bytes {
			return Err(LanguageError::Budget("immutable input storage"));
		}
		Ok(result)
	}
}
impl Program<Executable> {
	/// Immutable input binding history. Source export still retains the original input declarations.
	#[must_use]
	pub fn input_specializations(&self) -> &[InputSpecialization] {
		&self.state.verified.state.specializations
	}
}
