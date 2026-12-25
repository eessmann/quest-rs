//! Verify the multiplication trace against the approved occurrence order.
//! Provenance links distinguish successive products that reuse the first ID.
//! Historical source leaves can span several current occurrences.
use crate::{
	BoundRegion, DependencyEdge, DependencyKind, Error, Instruction, OccurrenceId, Operation,
	ProvenanceGraph, ProvenanceId, ProvenanceNode, Result,
};
use std::{
	collections::{BTreeMap, BTreeSet},
	sync::Arc,
};

#[derive(Clone, Copy, PartialEq, Eq)]
struct Endpoint {
	id: OccurrenceId,
	history: ProvenanceId,
}

impl From<&Instruction> for Endpoint {
	fn from(value: &Instruction) -> Self {
		Self {
			id: value.id,
			history: value.provenance,
		}
	}
}

pub(in crate::optimize) struct Product {
	earlier: Endpoint,
	later: Endpoint,
	trial: Instruction,
}

impl Product {
	pub(super) fn new(earlier: &Instruction, later: &Instruction, operation: Operation) -> Self {
		Self {
			earlier: earlier.into(),
			later: later.into(),
			trial: Instruction {
				id: earlier.id,
				provenance: earlier.provenance,
				source: earlier.source.clone(),
				angle_targets: Arc::from([]),
				operation,
			},
		}
	}

	pub(super) const fn inputs(&self) -> [ProvenanceId; 2] {
		[self.earlier.history, self.later.history]
	}

	pub(super) const fn trial(&self) -> &Instruction {
		&self.trial
	}
}

struct Step {
	earlier: Endpoint,
	later: Endpoint,
	result: Endpoint,
}

pub(in crate::optimize) struct Products(Vec<Step>);

impl Products {
	pub(in crate::optimize) fn new(count: usize) -> Result<Self> {
		let mut steps = Vec::new();
		steps
			.try_reserve_exact(count)
			.map_err(|_| Error::Budget("fusion witnesses"))?;
		Ok(Self(steps))
	}

	/// Only a committed intermediate can be displaced. A numerical source
	/// factor remains live until its input program drops.
	pub(super) fn extends_last(&self, previous: &Instruction) -> bool {
		self.0
			.last()
			.is_some_and(|last| last.result == Endpoint::from(previous))
	}

	pub(super) fn accept(
		&mut self,
		product: Product,
		id: OccurrenceId,
		history: ProvenanceId,
	) -> Instruction {
		self.0.push(Step {
			earlier: product.earlier,
			later: product.later,
			result: Endpoint { id, history },
		});
		Instruction {
			id,
			provenance: history,
			..product.trial
		}
	}

	/// Replay the committed products as left folds of contiguous input blocks.
	/// Each singleton and each operand consumes exactly one current occurrence.
	pub(in crate::optimize) fn verify(
		self,
		source: &BoundRegion,
		mut order: impl Iterator<Item = OccurrenceId>,
		output: &[Instruction],
		history: &ProvenanceGraph,
	) -> Result<Vec<DependencyEdge>> {
		// Only gates and phases may move within a checked schedule. Track
		// each input’s last fixed predecessor to exclude crossings in both directions.
		let mut boundary = None;
		let mut remaining = source
			.instructions()
			.iter()
			.map(|i| {
				let span = boundary;
				if fixed(i) {
					boundary = Some(i.id);
				}
				(i.id, (span, i))
			})
			.collect::<BTreeMap<_, _>>();
		if remaining.len() != source.instructions().len() {
			return Err(Error::InvalidId);
		}
		boundary = None;
		let mut outputs = BTreeSet::new();
		let mut steps = self.0.into_iter().peekable();
		let mut positions = BTreeMap::new();
		for (block, instruction) in output.iter().enumerate() {
			if !outputs.insert(instruction.id) {
				return Err(Error::InvalidId);
			}
			let mut consume = || {
				let id = order.next().ok_or(Error::InvalidId)?;
				let (span, input) = remaining.remove(&id).ok_or(Error::InvalidId)?;
				if boundary != span {
					return Err(Error::InvalidId);
				}
				if fixed(input) {
					boundary = Some(id);
				}
				positions.insert(
					id,
					Position {
						block,
						index: positions.len(),
						output: instruction.id,
					},
				);
				Ok::<_, Error>(input)
			};
			let first = consume()?;
			let mut current = Endpoint::from(first);
			while let Some(step) = steps.next_if(|step| step.earlier == current) {
				let next = consume()?;
				if !factor(first)
					|| !factor(next)
					|| !matches!(instruction.operation, Operation::Numerical { .. })
					|| step.later != Endpoint::from(next)
					|| !matches!(history.node(step.result.history)?, ProvenanceNode::Rewrite(inputs)
						if inputs == [current.history, next.provenance])
				{
					return Err(Error::InvalidId);
				}
				current = step.result;
			}
			if current != Endpoint::from(instruction) {
				return Err(Error::InvalidId);
			}
		}
		if steps.next().is_some() || order.next().is_some() || !remaining.is_empty() {
			return Err(Error::InvalidId);
		}
		Partition(positions).project(source.dependencies(), output)
	}
}

const fn fixed(instruction: &Instruction) -> bool {
	!matches!(
		instruction.operation,
		Operation::Gate { .. } | Operation::GlobalPhase { .. }
	)
}

const fn factor(instruction: &Instruction) -> bool {
	matches!(
		instruction.operation,
		Operation::Gate { .. } | Operation::Numerical { .. }
	)
}

struct Position {
	block: usize,
	index: usize,
	output: OccurrenceId,
}

struct Partition(BTreeMap<OccurrenceId, Position>);

impl Partition {
	/// Strict block order is a topological witness for every crossing edge.
	/// Wire dependencies follow the new schedule, including embedded predicates.
	fn project(
		&self,
		source: &[DependencyEdge],
		output: &[Instruction],
	) -> Result<Vec<DependencyEdge>> {
		let mut edges = Vec::new();
		for edge in source.iter().filter(|e| e.kind != DependencyKind::Quantum) {
			let before = self.0.get(&edge.before).ok_or(Error::InvalidId)?;
			let after = self.0.get(&edge.after).ok_or(Error::InvalidId)?;
			if before.block == after.block
				&& edge.kind == DependencyKind::Explicit
				&& before.index < after.index
			{
				continue;
			}
			if before.block >= after.block || before.output == after.output {
				return Err(Error::Cycle);
			}
			edges.push(DependencyEdge {
				before: before.output,
				after: after.output,
				kind: edge.kind,
			});
		}
		let mut last = BTreeMap::new();
		for instruction in output {
			for wire in instruction.operation.qubits() {
				if let Some(before) = last.insert(wire, instruction.id) {
					edges.push(DependencyEdge {
						before,
						after: instruction.id,
						kind: DependencyKind::Quantum,
					});
				}
			}
		}
		Ok(edges)
	}
}

#[cfg(test)]
mod tests;
