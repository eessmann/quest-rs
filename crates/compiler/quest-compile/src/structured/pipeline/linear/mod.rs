mod forecast;
use super::BlockCompare;
use forecast::compare;
#[cfg(test)]
mod tests;

use super::{Result, StructuredPipelineReport, admit_exact, amount};
use crate::{
	BudgetLease, BudgetLedger, CostComparison, OptimizerSnapshot, PassClaim, ScopedClaim,
	TargetOptions, TargetSkippedStage, TerminalStatus,
	structured::{
		edit::{Occurrence, Rewrite},
		exact::linear as exact,
		terminal::{
			charge_graph,
			linear::{Graph, Report as Terminal},
		},
	},
};
use quest_language::{classical::ScalarValue, ssa::linear::LinearId};

struct Report {
	claim: ScopedClaim,
	exact: Option<exact::Report>,
	terminal: Option<Terminal>,
	status: TerminalStatus,
	skipped: Vec<TargetSkippedStage>,
	_allowance: BudgetLease,
}

fn proof_bytes(report: &exact::Report) -> usize {
	let fixed = report
		.rewrites
		.capacity()
		.saturating_mul(size_of::<Rewrite>());
	report.rewrites.iter().fold(fixed, |bytes, rewrite| {
		bytes
			.saturating_add(
				rewrite
					.inputs
					.capacity()
					.saturating_mul(size_of::<Occurrence>()),
			)
			.saturating_add(
				rewrite
					.outputs
					.capacity()
					.saturating_mul(size_of::<LinearId>()),
			)
	})
}

fn exact_candidate(
	source: &Graph,
	ledger: &BudgetLedger,
) -> Result<Option<(Graph, exact::Report)>> {
	let blocks = source.program.blocks();
	let nodes = blocks.iter().try_fold(0usize, |n, b| {
		n.checked_add(b.instructions.len())
			.ok_or(crate::Error::WorkLimit)
	})?;
	charge_graph(nodes, blocks.len(), ledger)?;
	let walk = source.bank.values().fold(0usize, |n, body| {
		n.saturating_add(body.storage_walk_bytes())
	});
	let (options, storage, allowance) = admit_exact(source.lease.bytes(), walk, ledger)?;
	let (program, exact) = exact::optimize(&source.program, options)?;
	allowance.commit(amount(exact.summary.work)?)?;
	if exact.summary.claim().kind() == PassClaim::Unchanged {
		return Ok(None);
	}
	let graph = Graph::publish(
		program,
		source.bank.clone(),
		storage,
		proof_bytes(&exact),
		ledger,
	)?;
	Ok(Some((graph, exact)))
}

fn optimize(
	source: Graph,
	captures: &[ScalarValue],
	options: &TargetOptions,
	ledger: &BudgetLedger,
) -> Result<(Graph, Report)> {
	let blocks = source.program.blocks().len();
	let allowance = StructuredPipelineReport::reserve(ledger)?;
	let mut report = Report {
		claim: ScopedClaim::unchanged(OptimizerSnapshot::Structured(source.program.snapshot())),
		exact: None,
		terminal: None,
		status: TerminalStatus::Complete,
		skipped: Vec::with_capacity(3),
		_allowance: allowance,
	};
	report.skipped.push(TargetSkippedStage::WorkerSearch);
	let candidate = if options.target().deployment().distributed() {
		report
			.skipped
			.push(TargetSkippedStage::UnknownCommunication);
		None
	} else {
		match exact_candidate(&source, ledger) {
			Ok(candidate) => candidate,
			Err(error) => {
				report.status = error.exhaustion()?;
				return Ok((source, report));
			}
		}
	};

	let mut selected = source.fuse(captures, options, ledger, 0)?;
	report.status = selected.1.status;
	if let Some((graph, exact)) = candidate
		&& !matches!(
			report.status,
			TerminalStatus::WorkLimit | TerminalStatus::StorageLimit
		) {
		let challenger = graph.fuse(captures, options, ledger, proof_bytes(&exact))?;
		if challenger.1.status != TerminalStatus::Complete {
			report.status = challenger.1.status;
		}
		match compare(
			&challenger.0,
			&selected.0,
			captures,
			blocks,
			options,
			ledger,
		) {
			Ok(BlockCompare::Cost(CostComparison::Better)) => {
				report.exact = Some(exact);
				selected = challenger;
			}
			Ok(BlockCompare::EffectSequenceChanged) => report
				.skipped
				.push(TargetSkippedStage::EffectSequenceChanged),
			Ok(BlockCompare::Cost(CostComparison::Unscorable)) => report
				.skipped
				.push(TargetSkippedStage::StaticCostComparison),
			Ok(BlockCompare::Cost(_)) => {
				report.skipped.push(TargetSkippedStage::NoStrictImprovement);
			}
			Err(error) => report.status = error.exhaustion()?,
		}
	}
	let (graph, terminal) = selected;
	report.claim = if let Some(exact) = &report.exact {
		exact.summary.claim().then(terminal.claim)?
	} else {
		terminal.claim
	};
	report.terminal = Some(terminal);
	Ok((graph, report))
}
