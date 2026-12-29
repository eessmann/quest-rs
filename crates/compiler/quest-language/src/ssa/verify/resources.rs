//! Bound every candidate-dependent allocation before building any tables.
use super::{Body, CompileLimits, Owner, SemanticError, Tables};
use crate::{
	diagnostic::ResourceKind,
	semantic::{retained::sum, storage_size},
	ssa::{CoherentOperation as Op, InstructionKind as K, RoutineAngle, Type},
};

pub(super) fn charge(
	kind: ResourceKind,
	requested: usize,
	limit: usize,
) -> Result<usize, SemanticError> {
	limit.checked_sub(requested).ok_or_else(|| {
		SemanticError::limit(
			kind,
			requested,
			limit,
			"linear SSA verification budget exceeded",
		)
	})
}

fn bytes(count: usize, size: usize) -> Result<usize, SemanticError> {
	count
		.checked_mul(size)
		.ok_or_else(|| SemanticError::budget("verification working storage overflow"))
}

// Counting retained angle storage itself walks the source. Admit the
// doubling stack before that first traversal. The stack is released
// before verifier allocation, and the retained source already exceeds it.
fn source_nodes(angles: &[RoutineAngle], storage: usize) -> Result<usize, SemanticError> {
	let mut total = 0;
	for angle in angles {
		if let RoutineAngle::Expression(source) = angle
			&& source.is_exact()
		{
			let nodes = angle_nodes(source)?;
			let stack = bytes(nodes.max(2), size_of::<[usize; 2]>())?;
			charge(ResourceKind::StorageBytes, stack, storage)?;
			total = sum([total, nodes])?;
		}
	}
	Ok(total)
}

pub(super) fn angle_nodes(angle: &crate::Angle) -> Result<usize, SemanticError> {
	angle
		.equivalence_work_estimate()
		.ok()
		.and_then(|count| usize::try_from(count).ok())
		.ok_or_else(|| SemanticError::budget("coherent angle source size overflow"))
}

fn operand_nodes(op: &Op, storage: usize) -> Result<usize, SemanticError> {
	match op {
		Op::Gate { angles, .. } => source_nodes(angles, storage),
		Op::Matrix { .. } | Op::Fence => Ok(0),
		Op::Call(binding) => source_nodes(&binding.angles, storage),
		Op::Conjugation { outside, middle }
		| Op::Select {
			zero: outside,
			one: middle,
			..
		} => sum([
			source_nodes(&outside.angles, storage)?,
			source_nodes(&middle.angles, storage)?,
		]),
	}
}

pub(super) struct Admission {
	pub linear: usize,
	pub matrix_uses: usize,
	pub retained: usize,
	pub remaining: CompileLimits,
}

pub(super) fn admit<R: Owner>(
	program: &Tables<'_, R>,
	limits: CompileLimits,
) -> Result<Admission, SemanticError> {
	let mut remaining = limits;
	let mut blocks = program.blocks.len();
	let mut nodes = program.rows.len();
	let mut linear = 0;
	let mut matrix_uses = 0;
	// The inline coherent body is one additional block. Its optional
	// scalar binding block is already in the ordinary CFG table.
	for row in program.signatures() {
		if let Body::Coherent(body, _) = row.body {
			blocks = sum([blocks, 1])?;
			nodes = sum([nodes, body.instructions.len(), body.phase.len()])?;
			linear = sum([linear, body.linear_arguments.len()])?;
			for term in &body.phase {
				let count = source_nodes(std::slice::from_ref(&term.angle), limits.storage_bytes)
					.map_err(|error| error.at(term.span))?;
				nodes = sum([nodes, count])?;
			}
			for item in &body.instructions {
				if matches!(item.operation, Op::Matrix { .. }) {
					matrix_uses = sum([matrix_uses, 1])?;
				}
				let count = operand_nodes(&item.operation, limits.storage_bytes)
					.map_err(|error| error.at(item.span))?;
				nodes = sum([nodes, count])?;
				linear = sum([linear, item.linear_results.len()])?;
			}
		}
	}
	remaining.blocks = charge(ResourceKind::CompileBlocks, blocks, limits.blocks)?;
	remaining.slots = charge(
		ResourceKind::CompileSlots,
		program.slots.len(),
		limits.slots,
	)?;
	let mut storage = 0;
	let mut qubits = 0;
	let mut classical = 0;
	let mut rank = 1;
	for slot in program.slots {
		storage = sum([storage, storage_size(&slot.ty)?])?;
		if let Type::Qubit(width) = slot.ty {
			qubits = sum([qubits, width])?;
		} else {
			classical = sum([classical, 1])?;
			if let Type::Array { dimensions, .. } = &slot.ty {
				rank = rank.max(dimensions.len());
			}
		}
	}
	remaining.qubits = charge(ResourceKind::Qubits, qubits, limits.qubits)?;
	let mut partial = 0;
	for block in program.blocks {
		nodes = sum([nodes, block.arguments.len(), block.instructions.len()])?;
		linear = sum([linear, block.linear_arguments.len()])?;
		for item in &block.instructions {
			nodes = sum([nodes, item.results.len()])?;
			// A candidate can reuse the same value in arbitrarily many
			// factors. Bound the checks before constructing operand lists.
			if let K::Gate { modifiers, .. } | K::Call { modifiers, .. } = &item.kind
				&& let super::tables::Modifiers::Call(call) = R::modifiers(modifiers)
				&& let crate::ssa::Repetition::Loop(factors) = &call.repeat
			{
				nodes = sum([nodes, factors.len()])?;
			}
			// Repeating a single input in successive array literals can
			// multiply the payload while the candidate itself stays small.
			for result in &item.results {
				if matches!(result.ty, Type::Array { .. }) {
					storage = sum([storage, storage_size(&result.ty)?])?;
				}
			}
			linear = sum([
				linear,
				item.linear_results.len(),
				usize::from(item.order.is_some()),
			])?;
			if matches!(&item.kind, K::Store { place, .. } if !place.indices.is_empty()) {
				partial = sum([partial, 1])?;
			}
		}
	}
	remaining.nodes = charge(
		ResourceKind::CompileNodes,
		sum([nodes, linear])?,
		limits.nodes,
	)?;

	// Allow for nested operand scratch and type copies, definition tables,
	// last invocation counts, call graph, capture sets, two successors
	// per block, and simultaneous incoming/outgoing assignment facts including partial writes. Neither
	// the largest ID nor the declared width determines a table length.
	let retained = R::retained(program.candidate)?;
	let paths = bytes(partial, sum([128, bytes(rank, size_of::<usize>())?])?)?;
	let assignment = sum([bytes(classical, 512)?, bytes(paths, 4)?])?;
	let working = sum([
		storage,
		bytes(retained, 4)?,
		bytes(nodes, 256)?,
		bytes(linear, 256)?,
		bytes(blocks, sum([1536, assignment])?)?,
	])?;
	remaining.storage_bytes = charge(ResourceKind::StorageBytes, working, limits.storage_bytes)?;
	Ok(Admission {
		linear,
		matrix_uses,
		retained,
		remaining,
	})
}

pub(super) fn reserve<T>(
	count: usize,
	remaining: &mut CompileLimits,
) -> Result<Vec<T>, SemanticError> {
	remaining.storage_bytes = charge(
		ResourceKind::StorageBytes,
		bytes(count, size_of::<T>())?,
		remaining.storage_bytes,
	)?;
	let mut space = Vec::new();
	space
		.try_reserve_exact(count)
		.map_err(|_| SemanticError::budget("coherent verifier storage"))?;
	Ok(space)
}

pub(super) fn work(count: usize, remaining: &mut CompileLimits) -> Result<(), SemanticError> {
	remaining.nodes = charge(ResourceKind::CompileNodes, count, remaining.nodes)?;
	Ok(())
}
