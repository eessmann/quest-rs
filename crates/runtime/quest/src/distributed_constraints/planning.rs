//! Partition arithmetic, checked resource planning and collective capacity checks.
use super::types::{ConstraintLimits, ConstraintResources, RankPolicy};
use crate::{
	Error, Result,
	collective::{CollectiveEnvironment, NodePlacement, Step},
	environment::RuntimeResources,
	values::reserve_vec,
};
use quest_numerics::constraint_chart::CellWhitening;
use std::ops::Range;

pub(super) type ChartStep<'s, 'comm, 'runtime> = Step<'s, CollectiveEnvironment<'comm, 'runtime>>;

pub(super) fn partition(n: usize, rank: usize, parts: usize) -> Range<usize> {
	let base = n / parts;
	let rem = n % parts;
	let start = rank * base + rank.min(rem);
	start..start + base + usize::from(rank < rem)
}
pub(super) const fn owner(n: usize, index: usize, parts: usize) -> usize {
	let base = n / parts;
	let rem = n % parts;
	let large = (base + 1) * rem;
	if index < large {
		index / (base + 1)
	} else {
		rem + (index - large) / base
	}
}
pub(super) fn mul(a: usize, b: usize) -> Result<usize> {
	a.checked_mul(b).ok_or(Error::Overflow)
}
pub(super) fn add(a: usize, b: usize) -> Result<usize> {
	a.checked_add(b).ok_or(Error::Overflow)
}
pub(super) fn zeros(n: usize) -> Result<Vec<f64>> {
	let mut v = reserve_vec(n)?;
	v.resize(n, 0.);
	Ok(v)
}
pub(super) fn numerical<T>(r: quest_numerics::Result<T>) -> Result<T> {
	r.map_err(|_| Error::Value("cell mass whitening rejected"))
}
pub(super) fn finite(v: &[f64]) -> Result<()> {
	if v.iter().all(|x| x.is_finite()) {
		Ok(())
	} else {
		Err(Error::Value("nonfinite constraint arithmetic"))
	}
}
/// Every rank must pass the same dimensions, limits and rank policy.
pub(super) fn metadata(
	step: &mut ChartStep<'_, '_, '_>,
	cells: usize,
	d: usize,
	m: usize,
	limits: ConstraintLimits,
	policy: RankPolicy,
) -> Result<()> {
	for value in [
		cells,
		d,
		m,
		limits.max_rows,
		limits.max_constraints,
		limits.max_construct_work,
		limits.max_query_work,
		limits.max_transport_bytes,
		limits.max_local_bytes,
	] {
		step.require_equal(
			&u64::try_from(value)
				.map_err(|_| Error::Overflow)?
				.to_le_bytes(),
		);
	}
	for value in [
		policy.zero_at_most,
		policy.nonzero_at_least,
		policy.compatibility_tolerance,
	] {
		step.require_equal(&value.to_bits().to_le_bytes());
	}
	Ok(())
}
#[allow(
	clippy::too_many_arguments,
	reason = "Complete dimensions, ownership, actual source capacity and limits enter one checked planner"
)]
pub(super) fn plan(
	cells: usize,
	d: usize,
	m: usize,
	rank: usize,
	parts: usize,
	input_bytes: usize,
	limits: ConstraintLimits,
	policy: RankPolicy,
) -> Result<ConstraintResources> {
	let n = mul(cells, d)?;
	let local = mul(partition(cells, rank, parts).len(), d)?;
	let t = n.min(m);
	if cells == 0
		|| d == 0
		|| !parts.is_power_of_two()
		|| rank >= parts
		|| n > limits.max_rows
		|| m > limits.max_constraints
		|| !policy.zero_at_most.is_finite()
		|| !policy.nonzero_at_least.is_finite()
		|| policy.zero_at_most < 0.
		|| policy.nonzero_at_least <= policy.zero_at_most
		|| !policy.compatibility_tolerance.is_finite()
		|| policy.compatibility_tolerance < 0.
	{
		return Err(Error::Value("constraint dimensions/limits/rank policy"));
	}
	let entries = mul(local, m)?;
	let reflectors = mul(local, t)?;
	let mass = mul(mul(local, d)?, 8)?;
	let headers = mul(
		partition(cells, rank, parts).len(),
		size_of::<CellWhitening>(),
	)?;
	let retained = add(
		add(add(mul(add(entries, reflectors)?, 8)?, mass)?, headers)?,
		mul(m, size_of::<usize>())?,
	)?;
	let query_peak = add(
		mul(
			add(mul(local, 3)?, mul(partition(m, rank, parts).len(), 3)?)?,
			8,
		)?,
		8192,
	)?;
	let numerical_construct_work = add(
		mul(mul(mul(n, m)?, t.max(1))?, 16)?,
		mul(mul(mul(n, d)?, d)?, 16)?,
	)?;
	let numerical_query_work = mul(
		add(mul(n, t.max(1))?, add(mul(m, t.max(1))?, mul(n, d)?)?)?,
		32,
	)?;
	// Include scalar protocol processing even on empty physical-row owners.
	let scalar_steps = add(mul(m, t.max(1))?, mul(t.max(1), t.max(1))?)?;
	let protocol_work = add(
		mul(parts, 1024)?,
		mul(
			mul(scalar_steps, 64)?,
			add(
				usize::try_from(parts.ilog2()).map_err(|_| Error::Overflow)?,
				1,
			)?,
		)?,
	)?;
	let construct_work = add(numerical_construct_work, protocol_work)?;
	let query_work = add(numerical_query_work, protocol_work)?;
	let coordination = mul(mul(parts, parts)?, 8192)?;
	let ct = add(
		mul(
			mul(
				mul(add(mul(m, t.max(1))?, mul(t.max(1), t.max(1))?)?, parts)?,
				usize::try_from(parts.ilog2()).map_err(|_| Error::Overflow)? + 1,
			)?,
			32,
		)?,
		coordination,
	)?;
	let qt = add(
		mul(
			mul(add(mul(m, t.max(1))?, mul(t.max(1), t.max(1))?)?, parts)?,
			64,
		)?,
		coordination,
	)?;
	let peak = add(add(retained, input_bytes)?, add(mul(d, 8)?, 8192)?)?;
	if construct_work > limits.max_construct_work
		|| query_work > limits.max_query_work
		|| add(ct, qt)? > limits.max_transport_bytes
	{
		return Err(Error::Value("constraint work/transport budget"));
	}
	Ok(ConstraintResources {
		local_rows: local,
		local_matrix_entries: entries,
		local_reflector_entries: reflectors,
		retained_bytes: retained,
		construction_peak_bytes: peak,
		query_peak_bytes: query_peak,
		construct_work,
		query_work,
		construction_transport_bytes: ct,
		query_transport_bytes: qt,
		max_packet_bytes: 32,
	})
}
/// The live peak on the most loaded rank must fit one rank's and one node's budget.
pub(super) fn capacity(
	step: &mut ChartStep<'_, '_, '_>,
	resources: &RuntimeResources,
	extra: usize,
	limits: ConstraintLimits,
	placement: NodePlacement,
) -> Result<()> {
	let peak = add(resources.allocated_bytes(), extra)?;
	let maximum = step.agree_max(peak)?;
	if maximum > limits.max_local_bytes
		|| mul(maximum, placement.ranks_per_node(step.ranks()))
			.map_or(true, |v| v > placement.node_budget.bytes())
	{
		return Err(Error::Value("constraint live rank/node capacity"));
	}
	Ok(())
}
