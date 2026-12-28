//! Execute the checked invocation with the native resources of its dispatch.
use super::{
	Environment, Error, Execution, GateRecipeLibrary, NumericalStamp, PreparedProgram, QubitCount,
	Requests, Result,
};
use crate::execution::profiles::PreparedOperations;
use quest_compile::{
	__macro_support::Invocation,
	language::{
		quantum::RetainedStorage, semantic::CompileLimits, vm::direct::prepared::PreparedDispatch,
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
		if !source
			.verified()
			.runnable()
			.is_some_and(|entry| entry.owns(dispatch))
		{
			return Err(Error::Value("prepared dispatch publication mismatch"));
		}
		let width = dispatch.num_qubits().ok_or(Error::Overflow)?;
		QubitCount::new(width)?;
		let inputs = self.resources.preparation_inputs()?;
		let mut requests = Requests::new(&inputs, width)?.with_library(library);
		// The native request includes the active table and its bank.
		// Retain the original syntax and source coordinates once as well.
		let requested = dispatch
			.retained_bytes()
			.checked_add(size_of::<Invocation>())
			.ok_or(Error::Overflow)?;
		let available = inputs
			.available
			.checked_sub(requested)
			.ok_or(Error::Budget {
				requested,
				available: inputs.available,
			})?;
		requests.fixed(source_storage(&source, available)?)?;
		let operations = PreparedOperations::request(&mut requests, dispatch)?;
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

fn source_storage(source: &Invocation, available: usize) -> Result<usize> {
	let mut storage = RetainedStorage::for_publication();
	let verified = source.verified();
	let mut remaining = available;
	let same = source.original().verified().snapshot() == verified.snapshot();
	if !same {
		let (_, scratch) = RetainedStorage::execution_walk(verified);
		if scratch > remaining.saturating_sub(verified.retained_bytes()) {
			return Err(Error::Circuit(quest_compile::Error::StorageLimit));
		}
		let bytes = storage.execution(verified)?;
		remaining = remaining
			.checked_sub(bytes)
			.and_then(|n| n.checked_sub(storage.index_bytes()))
			.ok_or(Error::Circuit(quest_compile::Error::StorageLimit))?;
	}
	let limits = CompileLimits {
		storage_bytes: remaining,
		nodes: usize::MAX,
		..CompileLimits::default()
	};
	let original = source
		.original()
		.retained_bytes_with(&mut storage, limits)
		.map_err(|_| Error::Circuit(quest_compile::Error::StorageLimit))?;
	original
		.checked_add(size_of::<Invocation>())
		.and_then(|bytes| bytes.checked_sub(if same { verified.retained_bytes() } else { 0 }))
		.ok_or(Error::Overflow)
}
