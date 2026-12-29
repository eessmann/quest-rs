//! A terminal window owns the exact product of its independently checked local input.
mod check;
use super::{Result, Search, StructuredOccurrence, count, selections};
use crate::{
	BudgetCategory, BudgetLease, BudgetLedger, Error, FusedRegion, FusionStatus, Operation,
	TargetOptions, TerminalStatus, structured::edit::Editor,
};
use quest_language::{
	semantic::CompileLimits,
	ssa::{self, LinearId, SlotId, VerifiedRoutineProgram as Owner},
};

pub struct Window {
	inputs: Vec<StructuredOccurrence>,
	interface: Vec<(SlotId, usize)>,
	outputs: Vec<LinearId>,
	bindings: Vec<Vec<usize>>,
	fused: FusedRegion,
	lease: BudgetLease,
}

impl Window {
	pub(in crate::structured) fn retained_bytes(&self) -> crate::Result<usize> {
		self.lease.standalone_bytes()
	}
	pub fn inputs(&self) -> &[StructuredOccurrence] {
		&self.inputs
	}
	pub fn interface(&self) -> &[(SlotId, usize)] {
		&self.interface
	}
	pub fn outputs(&self) -> &[LinearId] {
		&self.outputs
	}
	pub fn operations(&self) -> impl ExactSizeIterator<Item = &Operation> + Clone {
		self.fused
			.instructions()
			.iter()
			.map(crate::Instruction::operation)
	}
}

/// Borrowed only through a selected plan at a position on its actual execution.
pub struct Site<'a> {
	/// Stable window index. Physical positions are (ordinal, operation index).
	pub ordinal: usize,
	/// Interface slots corresponding to this gate's ordered controls and targets.
	pub operands: &'a [usize],
	/// The last source gate gathers its own operands and then emits the entire product.
	pub emission: Option<&'a Window>,
}

#[derive(Default)]
pub(in crate::structured) struct Selections {
	pub windows: Vec<Window>,
	pub fusion: Option<FusionStatus>,
}

impl Selections {
	pub fn affects(&self, block: ssa::BlockId) -> bool {
		self.windows
			.binary_search_by_key(&Some(block), |window| {
				window.inputs.first().map(|op| op.block)
			})
			.is_ok()
	}

	pub fn site(&self, handle: ssa::BlockHandle, index: usize) -> Option<Site<'_>> {
		let ordinal = self.windows.partition_point(|w| {
			w.inputs
				.last()
				.is_some_and(|last| (last.block, last.instruction) < (handle.id(), index))
		});
		let window = self.windows.get(ordinal)?;
		let position = window
			.inputs
			.binary_search_by_key(&(handle.id(), index), |i| (i.block, i.instruction))
			.ok()?;
		Some(Site {
			ordinal,
			operands: window.bindings.get(position)?,
			emission: (position.checked_add(1)? == window.inputs.len()).then_some(window),
		})
	}
}

pub(in crate::structured) fn select(
	source: &Owner,
	options: &TargetOptions,
	ledger: &BudgetLedger,
) -> Result<(Selections, TerminalStatus)> {
	if !super::can_fuse(options) {
		return Ok((Selections::default(), TerminalStatus::Complete));
	}
	let mut search = Search {
		ledger,
		options,
		status: TerminalStatus::Complete,
		fusion: None,
	};
	let (windows, status) = match collect(source, &mut search) {
		Ok(windows) => (windows, search.status),
		Err(error) => (Vec::new(), error.exhaustion()?),
	};
	Ok((
		Selections {
			windows,
			fusion: search.fusion,
		},
		status,
	))
}

fn collect(source: &Owner, search: &mut Search<'_>) -> Result<Vec<Window>> {
	let ledger = search.ledger;
	let mut windows = Vec::new();
	let bytes = source
		.retained_bytes()
		.saturating_sub(source.capture_bytes());
	let work = bytes.saturating_mul(8);
	let _scratch = ledger.reserve(
		BudgetCategory::Candidate,
		count(work)?,
		count(bytes.saturating_mul(16))?,
	)?;
	let compile = CompileLimits {
		storage_bytes: source
			.retained_bytes()
			.saturating_add(bytes.saturating_mul(12)),
		..Default::default()
	};
	let mut editor = Editor::bound(source, compile, work)?;
	let table = source.program();
	let facts = check::Constants::read(source);
	for block in &table.blocks {
		let row = table.routine(block.region).ok_or(Error::InvalidId)?;
		if !matches!(row.body, ssa::RoutineBody::ControlFlow { .. }) {
			continue;
		}
		let handle = source.block_handle(block.id).ok_or(Error::InvalidId)?;
		let view = match editor.block(handle) {
			Ok(view) => view,
			Err(error) => {
				search.status = super::StructuredTerminalError::from(error).exhaustion()?;
				break;
			}
		};
		let mut check = check::BlockCheck::new(source, handle, &facts)?;
		for (positions, gates) in selections(block, &view) {
			let product = search.search(&gates, |wires, bound, fused, mut lease| {
				// The product lease already covers its physical operations and matrix storage.
				// Add the source map, including nested operand lists and Vec growth.
				let operands = gates
					.iter()
					.fold(0usize, |n, g| n.saturating_add(g.wires.len()));
				let metadata = positions
					.len()
					.saturating_mul(256)
					.saturating_add(operands.saturating_mul(128))
					.saturating_add(size_of::<Window>().saturating_mul(4));
				ledger.extend(&mut lease, count(metadata)?)?;
				let inputs = positions
					.iter()
					.zip(&gates)
					.map(|(&instruction, gate)| StructuredOccurrence {
						block: block.id,
						instruction,
						span: gate.span,
					})
					.collect();
				check.admit(inputs, &wires, bound, fused, lease, ledger)
			});
			// Each verified local winner is already admitted. Exhaustion drops
			// only the current trial, even at the last Gram check.
			match product {
				Ok(Some(window)) => windows.push(window),
				Ok(None) => (),
				Err(error) => search.status = error.exhaustion()?,
			}
			if matches!(
				search.status,
				TerminalStatus::WorkLimit | TerminalStatus::StorageLimit
			) {
				return Ok(windows);
			}
		}
	}
	Ok(windows)
}
