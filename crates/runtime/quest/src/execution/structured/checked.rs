//! Execute the checked invocation with the native resources of its dispatch.
use super::{
	Environment, Error, Execution, GateRecipeLibrary, NumericalStamp, PreparedProgram, QubitCount,
	Requests, Result,
};
use crate::execution::profiles::PreparedOperations;
use quest_compile::{
	__macro_support::Invocation,
	language::{
		quantum::RetainedStorage,
		semantic::{CompileLimits, template},
		ssa::VerifiedRoutineProgram,
		vm::direct::prepared::PreparedDispatch,
	},
};

pub(super) struct Routines {
	pub(super) source: Invocation,
	pub(super) operations: PreparedOperations,
}

impl Environment {
	// The compiler stage owns both the original invocation and its dispatch.
	// Only the coordinated stage switch makes this a public preparation input.
	#[cfg_attr(
		not(test),
		expect(dead_code, reason = "awaits consuming compiler stage switch")
	)]
	pub(super) fn prepare_checked(
		&self,
		source: Invocation,
		dispatch: &PreparedDispatch,
		library: Option<&mut GateRecipeLibrary>,
	) -> Result<PreparedProgram<'_>> {
		let width = width(&source, dispatch)?;
		let inputs = self.resources.preparation_inputs()?;
		let mut requests = Requests::new(&inputs, width)?.with_library(library);
		requests.fixed(INLINE_SOURCE)?;
		charge_source(&mut requests, &source, dispatch)?;
		let operations = PreparedOperations::open(&mut requests, dispatch)?;
		let admitted = requests.admit()?;
		let (reservation, _uploads) = admitted.reserve(&self.resources)?;
		let stamp = NumericalStamp::new(&self.resources, width, &admitted, &inputs, None);
		Ok(PreparedProgram {
			report: admitted.preparation_report(),
			pools: admitted.materialize()?,
			stamp,
			_reservation: reservation,
			qubits: width,
			claim: None,
			portable_plan: None,
			execution: Execution::Routines(Routines { source, operations }),
		})
	}
}

pub(super) fn width(source: &Invocation, dispatch: &PreparedDispatch) -> Result<usize> {
	if !source
		.verified()
		.runnable()
		.is_some_and(|entry| entry.owns(dispatch))
	{
		return Err(Error::Value("prepared dispatch publication mismatch"));
	}
	let width = dispatch.num_qubits().ok_or(Error::Overflow)?;
	QubitCount::new(width)?;
	Ok(width)
}

// The caller either charges these two handles here or has prepaid the
// complete job slot which will contain both of them.
pub(super) const INLINE_SOURCE: usize = size_of::<Invocation>() + size_of::<PreparedDispatch>();

pub(super) fn charge_source(
	requests: &mut Requests<'_>,
	source: &Invocation,
	dispatch: &PreparedDispatch,
) -> Result<()> {
	// The source and any edited execution share allocations, including
	// symbolic angles referenced by more than one capture index. Measure
	// both with the same index instead of subtracting a per-slot estimate.
	requests.fixed(
		dispatch
			.retained_bytes()
			.checked_sub(size_of::<PreparedDispatch>())
			.ok_or(Error::Overflow)?,
	)?;
	requests.fixed(source_storage(
		source.original(),
		source.verified(),
		requests.remaining()?,
	)?)
}

fn source_storage(
	original: &template::Invocation,
	verified: &VerifiedRoutineProgram,
	available: usize,
) -> Result<usize> {
	let mut storage = RetainedStorage::for_publication();
	let (execution, scratch) = if original.verified().snapshot() == verified.snapshot() {
		(0, 0)
	} else {
		// Bound the execution walk before growing its index. The raw
		// publication charge counts exact angles once per capture key.
		// Only the shared walk knows how much the owners retain together.
		let (_, scratch) = RetainedStorage::execution_walk(verified);
		if scratch > available {
			return Err(Error::Circuit(quest_compile::Error::StorageLimit));
		}
		(storage.execution(verified)?, scratch)
	};
	// Only the execution index survives into the source walk.
	let limits = CompileLimits {
		storage_bytes: available
			.checked_sub(execution)
			.and_then(|n| n.checked_sub(storage.index_bytes()))
			.ok_or(Error::Circuit(quest_compile::Error::StorageLimit))?,
		nodes: usize::MAX,
		..CompileLimits::default()
	};
	let original = original
		.retained_bytes_with(&mut storage, limits)
		.map_err(|_| Error::Circuit(quest_compile::Error::StorageLimit))?;
	let retained = original.checked_add(execution).ok_or(Error::Overflow)?;
	// Both immutable owners remain live during the first walk too.
	if scratch > available.saturating_sub(retained) {
		return Err(Error::Circuit(quest_compile::Error::StorageLimit));
	}
	Ok(retained)
}

#[cfg(test)]
mod tests {
	use super::{CompileLimits, RetainedStorage, source_storage};
	use googletest::prelude::*;
	use quest_compile::{
		__macro_support::invoke,
		Angle,
		language::{GateKind, ssa::InstructionKind},
	};

	#[gtest]
	fn an_edited_table_adds_no_second_charge_for_shared_exact_captures() -> Result<()> {
		let mut angle = Angle::pi(1, 4096)?;
		for _ in 0..9 {
			angle = angle.added(&angle)?;
		}
		let source = invoke! {
			qubit q;
			rz(${angle.clone()}) q;
			rz(${angle}) q;
		}?;
		let original = source.original();
		let owner = source.verified();
		verify_eq!(owner.captures().exact.len(), 2)?;
		let mut table = owner.program().clone();
		let gate = table
			.blocks
			.iter_mut()
			.flat_map(|block| &mut block.instructions)
			.find_map(|item| match &mut item.kind {
				InstructionKind::Gate { gate, .. } => Some(gate),
				_ => None,
			})
			.or_fail()?;
		verify_eq!(*gate, GateKind::Rz)?;
		*gate = GateKind::Ry;
		let edited =
			table.verify_with_captures(owner.captures().clone(), CompileLimits::default())?;
		verify_ne!(owner.snapshot(), edited.snapshot())?;
		// Only a second table is new. Both capture banks and both
		// indices into the angle still refer to the same allocations.
		let original_bytes = source_storage(original, owner, usize::MAX)?;
		let extra = edited
			.retained_bytes()
			.checked_sub(edited.capture_bytes())
			.or_fail()?;
		let expected = original_bytes.checked_add(extra).or_fail()?;
		let scratch = original
			.storage_walk()
			.1
			.checked_add(RetainedStorage::execution_walk(&edited).1)
			.or_fail()?;
		let mut high = expected.checked_add(scratch).or_fail()?;
		let measure = |available| source_storage(original, &edited, available);
		verify_eq!(measure(high)?, expected)?;
		let mut low = expected;
		while low < high {
			let mid = low.midpoint(high);
			match measure(mid) {
				Ok(_) => high = mid,
				Err(crate::Error::Circuit(quest_compile::Error::StorageLimit)) => {
					low = mid.checked_add(1).or_fail()?;
				}
				Err(e) => return Err(e.into()),
			}
		}
		verify_eq!(measure(high)?, expected)?;
		verify_true!(matches!(
			measure(high.checked_sub(1).or_fail()?),
			Err(crate::Error::Circuit(quest_compile::Error::StorageLimit))
		))?;
		verify_eq!(measure(high)?, expected)
	}
}
