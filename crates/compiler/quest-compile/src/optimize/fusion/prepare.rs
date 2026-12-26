//! Precharge one complete ordering witness before considering any products.
//! This leaves room to verify and publish a prefix on optional exhaustion.
use super::Products;
use crate::{
	BoundRegion, BudgetCategory, BudgetLease, BudgetLedger, DependencyEdge, Error, Instruction,
	Operation, ProvenanceGraph, Result,
};
use std::sync::Arc;

pub(in crate::optimize) struct Prepared {
	pub trace: Products,
	pub history: ProvenanceGraph,
	pub graph_limit: usize,
	pub work: usize,
	pub provenance: Option<BudgetLease>,
	_scratch: Option<BudgetLease>,
}

impl Prepared {
	pub fn new(
		source: &BoundRegion,
		max_work: usize,
		max_bytes: usize,
		request: Option<&BudgetLedger>,
	) -> Result<Self> {
		// Covers the first operand-count pass, including boxed conditionals.
		let visits = source.storage_walk_work();
		if visits > max_work {
			return Err(Error::Budget("fusion preparation work"));
		}
		claim(request, visits, 0, BudgetCategory::Verification)?;
		let count = source.instructions().len();
		let wires = source.instructions().iter().try_fold(0usize, |total, i| {
			total
				.checked_add(operand_count(i)?)
				.ok_or(Error::Budget("fusion work"))
		})?;
		let forecast = Forecast::new(source, wires)?;
		let work = visits
			.checked_add(forecast.work)
			.filter(|work| *work <= max_work)
			.ok_or(Error::Budget("fusion verification work"))?;
		let scratch = claim(
			request,
			forecast.work,
			forecast.bytes,
			BudgetCategory::Verification,
		)?;
		// Portable callers cover the witness and rewrite report from the
		// provenance allowance. Terminal scratch has a separate request lease.
		let available = if request.is_some() {
			max_bytes
		} else {
			max_bytes
				.checked_sub(forecast.bytes)
				.ok_or(Error::Budget("fusion proof storage"))?
		};
		let cap = available.min(source.limits().max_provenance_bytes);
		let graph_limit = graph_bytes(source, count)?.min(cap);
		let provenance = claim(request, 0, graph_limit, BudgetCategory::Provenance)?;
		let history = ProvenanceGraph::edit(Arc::clone(source.provenance_arc()), graph_limit)?;
		Ok(Self {
			trace: Products::new(count)?,
			history,
			graph_limit,
			work,
			provenance,
			_scratch: scratch,
		})
	}
}

fn claim(
	request: Option<&BudgetLedger>,
	work: usize,
	bytes: usize,
	category: BudgetCategory,
) -> Result<Option<BudgetLease>> {
	request
		.map(|ledger| {
			ledger.reserve(
				category,
				u64::try_from(work).map_err(|_| Error::Budget("fusion work"))?,
				u64::try_from(bytes).map_err(|_| Error::Budget("fusion storage"))?,
			)
		})
		.transpose()
}

fn graph_bytes(source: &BoundRegion, count: usize) -> Result<usize> {
	// The edit starts with a compact copy. Both growable banks double
	// from a minimum of four entries, at most one node and two input IDs
	// are appended per replacement.
	source
		.provenance()
		.retained_bytes()?
		.checked_mul(2)
		.and_then(|old| count.max(4).checked_mul(128)?.checked_add(old))
		.ok_or(Error::Budget("fusion provenance storage"))
}

fn operand_count(i: &Instruction) -> Result<usize> {
	let operands = i.operation().operands();
	operands
		.targets()
		.len()
		.checked_add(operands.controls().len())
		.ok_or(Error::Budget("fusion operand work"))
}

/// Interface discovery, ordered target lookup, control matching, the pair
/// heuristic and two provenance inputs. Historical evidence sizes are cached.
pub(super) fn proposal_work(earlier: &Instruction, later: &Instruction) -> Result<usize> {
	operand_count(earlier)?
		.checked_add(operand_count(later)?)
		.and_then(|n| n.checked_add(1)?.checked_pow(2))
		.and_then(|n| n.checked_mul(4)?.checked_add(8))
		.ok_or(Error::Budget("fusion proposal work"))
}

struct Forecast {
	work: usize,
	bytes: usize,
}

impl Forecast {
	fn new(source: &BoundRegion, wires: usize) -> Result<Self> {
		let count = source.instructions().len();
		let edges = source.dependencies().len();
		let payload = source.storage_walk_work();
		let history = source.provenance().copy_work()?;
		let bindings = source.binding_storage().len();
		let height = usize::try_from(count.max(wires).max(payload).checked_ilog2().unwrap_or(0))
			.map_err(|_| Error::Budget("fusion index work"))?
			.saturating_add(2);
		// Per-item index operations for ordering, replay, projection, plan
		// validation and depth estimates. Publication also looks up each
		// survivor, scans the output edges and indexes each wire and hazard.
		// Scan the ordered product factors for eligible operations, shared
		// signed controls and the first appearance of each target.
		// Each projected wire occurs at most as often as in its input factors.
		// Only terminal scheduling can invert a pair, and precharges those
		// comparisons separately when it verifies the proposed schedule.
		let work = weighted(&[
			(count, 27),
			(edges, 9),
			(wires, 13),
			(payload, 2),
			(bindings, 1),
		])
		.and_then(|n| n.checked_mul(height))
		.and_then(|n| n.checked_add(history.checked_mul(4)?))
		.ok_or(Error::Budget("fusion verification work"))?;

		// B-tree roots plus occurrence indices, steps, report vectors,
		// projected edges, wire indices, and the replacement validator.
		// Its identity walk can add at most one new payload per two inputs.
		let edge_bytes = const { 4 * size_of::<DependencyEdge>() };
		// The publication verifier holds the input and factor indices,
		// an ordered factor view, inversion slots and the current wire set.
		let occurrence_bytes =
			const { 2048 + size_of::<&Instruction>() + size_of::<(usize, &Operation)>() };
		let bytes = weighted(&[
			(count, occurrence_bytes),
			(edges, edge_bytes),
			(wires, 384 + 384),
			(bindings, 512),
		])
		.and_then(|n| n.checked_add(source.storage_walk_bytes()))
		.and_then(|n| n.checked_add(if count == 0 { 0 } else { 8192 }))
		.ok_or(Error::Budget("fusion verification storage"))?;
		Ok(Self { work, bytes })
	}
}

fn weighted(costs: &[(usize, usize)]) -> Option<usize> {
	costs.iter().try_fold(0usize, |total, &(items, unit)| {
		total.checked_add(items.checked_mul(unit)?)
	})
}
