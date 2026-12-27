//! Which finite formals are used by a compound exact expression?
//! Work upwards once through the checked graph, including inactive calls.
//! A direct signed leaf can take opaque radians unless a child needs it exact.
use super::{Entry, Error, Result, bytes, reserve, work};
use crate::{
	semantic::CompileLimits,
	ssa::{CoherentOperation, RoutineAngle, RoutineBody, RoutineId, RoutineProgram, Type},
};

fn formals(program: &RoutineProgram, id: RoutineId) -> Result<impl Iterator<Item = usize> + '_> {
	let row = program.routine(id).ok_or(Error::InvalidId)?;
	Ok(row.parameters.iter().filter_map(|slot| {
		matches!(program.slots.get(slot.index())?.ty, Type::Scalar(_)).then_some(slot.index())
	}))
}

pub(super) fn required(entry: &Entry, limits: &mut CompileLimits) -> Result<Vec<bool>> {
	if entry.angles == 0 {
		return Ok(Vec::new());
	}
	reserve(limits, entry.angles)?;
	let program = entry.owner.program();
	let mut scratch = *limits;
	work(&mut scratch, program.slots.len())?;
	work(&mut scratch, program.routines.len())?;
	reserve(&mut scratch, program.slots.len())?;
	reserve(
		&mut scratch,
		bytes::<(usize, RoutineId)>(program.routines.len())?,
	)?;
	let mut required = vec![false; program.slots.len()];
	// The verifier proves call_frames strictly decreases along each edge.
	let mut order = Vec::with_capacity(program.routines.len());
	for row in &program.routines {
		if matches!(row.body, RoutineBody::Coherent(_)) {
			order.push((
				entry.owner.call_frames(row.id).ok_or(Error::InvalidId)?,
				row.id,
			));
		}
	}
	order.sort_unstable();
	for (_, id) in order {
		let row = program.routine(id).ok_or(Error::InvalidId)?;
		let RoutineBody::Coherent(body) = &row.body else {
			return Err(Error::InvalidId);
		};
		work(&mut scratch, body.instructions.len())?;
		for term in &body.phase {
			mark(&term.angle, false, &mut required, &mut scratch)?;
		}
		for item in &body.instructions {
			if let CoherentOperation::Gate { angles, .. } = &item.operation {
				for angle in angles {
					mark(angle, false, &mut required, &mut scratch)?;
				}
			}
			for binding in item.operation.bindings() {
				let child = program.routine(binding.routine).ok_or(Error::InvalidId)?;
				work(&mut scratch, child.parameters.len())?;
				for (angle, slot) in binding
					.angles
					.iter()
					.zip(formals(program, binding.routine)?)
				{
					let exact = *required.get(slot).ok_or(Error::InvalidId)?;
					mark(angle, exact, &mut required, &mut scratch)?;
				}
			}
		}
	}
	limits.nodes = scratch.nodes;
	let mut result = Vec::with_capacity(entry.angles);
	for slot in formals(program, entry.id)? {
		result.push(*required.get(slot).ok_or(Error::InvalidId)?);
	}
	Ok(result)
}

fn mark(
	source: &RoutineAngle,
	exact: bool,
	required: &mut [bool],
	limits: &mut CompileLimits,
) -> Result<()> {
	work(limits, 1)?;
	let RoutineAngle::Expression(angle) = source else {
		return Ok(());
	};
	if !exact && angle.is_signed_parameter() {
		return Ok(());
	}
	let nodes =
		usize::try_from(angle.equivalence_work_estimate()?).map_err(|_| Error::WorkLimit)?;
	work(limits, nodes)?;
	if bytes::<[u8; 512]>(nodes.max(2))? > limits.storage_bytes {
		return Err(Error::StorageLimit);
	}
	// The original source, including cancelled leaves, determines legality.
	for parameter in angle.parameters()? {
		*required
			.get_mut(parameter.index())
			.ok_or(Error::InvalidId)? = true;
	}
	Ok(())
}
