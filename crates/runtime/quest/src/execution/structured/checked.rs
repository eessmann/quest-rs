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
	requests.fixed(source_storage(source, requests.remaining()?)?)
}

fn source_storage(source: &Invocation, available: usize) -> Result<usize> {
	let mut storage = RetainedStorage::for_publication();
	let verified = source.verified();
	let execution = if source.original().verified().snapshot() == verified.snapshot() {
		0
	} else {
		// The execution walk needs its own scratch before it can measure
		// the live snapshot. Its index survives until the source walk ends.
		let (_, scratch) = RetainedStorage::execution_walk(verified);
		if scratch > available.saturating_sub(verified.retained_bytes()) {
			return Err(Error::Circuit(quest_compile::Error::StorageLimit));
		}
		storage.execution(verified)?
	};
	let limits = CompileLimits {
		storage_bytes: available
			.checked_sub(execution)
			.and_then(|n| n.checked_sub(storage.index_bytes()))
			.ok_or(Error::Circuit(quest_compile::Error::StorageLimit))?,
		nodes: usize::MAX,
		..CompileLimits::default()
	};
	let original = source
		.original()
		.retained_bytes_with(&mut storage, limits)
		.map_err(|_| Error::Circuit(quest_compile::Error::StorageLimit))?;
	original.checked_add(execution).ok_or(Error::Overflow)
}
