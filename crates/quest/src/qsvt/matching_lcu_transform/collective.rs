//! Collective complete-transform admission and replay in one native effect.
use super::{
	Error, ReplayGateExecutor, Reservation, Result, TransformExecutionLimits,
	TransformExecutionResources, TransformLayout, TransformSchedule, TransformStep, add, counts,
	dryrun, mul, pattern_floor, peak, preflight_floor,
};
use crate::collective::{
	CollectiveEnvironment, CollectiveRegister, ExecutionContext, Operation, Sequence,
};
use crate::qsvt::matching_lcu::collective::PreparedMatchingLcu;
use crate::qsvt::matching_lcu::telemetry::RoutingTelemetry;
fn word(n: usize) -> crate::Result<u64> {
	u64::try_from(n).map_err(|_| Error::Overflow)
}
fn payload(step: TransformStep) -> [u8; 32] {
	let words = match step {
		TransformStep::Hadamard => [0, 0, 0, 0],
		TransformStep::ResponseRotation(a) => [1, a.to_bits(), 0, 0],
		TransformStep::Projector {
			left,
			angle,
			response,
		} => [2, angle.to_bits(), u64::from(left), u64::from(response)],
		TransformStep::Oracle { adjoint, response } => {
			[3, u64::from(adjoint), u64::from(response), 0]
		}
	};
	let mut b = [0; 32];
	for (chunk, w) in b.as_chunks_mut::<8>().0.iter_mut().zip(words) {
		chunk.copy_from_slice(&w.to_le_bytes());
	}
	b
}
fn frame(
	source: &PreparedMatchingLcu<'_, '_, '_>,
	response: usize,
	schedule: &TransformSchedule,
	l: TransformExecutionLimits,
) -> Result<Vec<u8>> {
	let mut b = crate::values::reserve_vec(1024)?;
	if b.capacity() > 4096 {
		return Err(Error::Value("LCU transform frame capacity").into());
	}
	let mut push = |n: u64| b.extend_from_slice(&n.to_le_bytes());
	for n in [
		source.num_qubits().get(),
		response,
		schedule.degree(),
		l.max_degree,
		l.max_schedule_steps,
		l.max_queries,
		l.max_constructor_work,
		l.max_preflight_work,
		l.max_local_bytes,
		l.max_rank_work,
		l.max_aggregate_work,
		l.max_native_dispatches,
		l.max_application_bytes,
		l.max_control_calls,
	] {
		push(word(n)?);
	}
	let d = schedule.descriptor();
	for n in [
		d.rows,
		d.cols,
		d.layout.num_qubits,
		d.layout.system_mask,
		d.layout.workspace_mask,
		d.layout.clean_workspace_mask,
		d.layout.clean_workspace_value,
		d.left.fixed_mask,
		d.left.fixed_value,
		d.left.logical_range.start,
		d.left.logical_range.end,
		d.right.fixed_mask,
		d.right.fixed_value,
		d.right.logical_range.start,
		d.right.logical_range.end,
		source.targets().len(),
	] {
		push(word(n)?);
	}
	for n in [
		d.normalization.to_bits(),
		d.source_identity,
		d.construction_identity,
		u64::from(d.errors.binary64_parameters),
		u64::from(d.errors.preparation.is_some()),
		d.errors.preparation.unwrap_or(0.).to_bits(),
		u64::from(d.errors.encoding.is_some()),
		d.errors.encoding.unwrap_or(0.).to_bits(),
		schedule.readout_phase().to_bits(),
		schedule.conversion_roundoff_estimate().to_bits(),
		u64::from(schedule.projector_response_bound().is_some()),
		schedule.projector_response_bound().unwrap_or(0.).to_bits(),
	] {
		push(n);
	}
	for &t in source.targets() {
		push(word(t)?);
	}
	Ok(b)
}
/// One immutable schedule over K independently guarded sparse sources and native scratches.
pub struct PreparedMatchingLcuTransform<'env, 'comm, 'runtime> {
	environment: &'env CollectiveEnvironment<'comm, 'runtime>,
	source: PreparedMatchingLcu<'env, 'comm, 'runtime>,
	schedule: TransformSchedule,
	layout: TransformLayout,
	executor: ReplayGateExecutor<'env>,
	_reservation: Reservation<'env>,
	limits: TransformExecutionLimits,
	id: Sequence,
	constructor_work: usize,
	last_apply_telemetry: Option<RoutingTelemetry>,
}
impl<'comm, 'runtime> CollectiveEnvironment<'comm, 'runtime> {
	/// Bind identical compiled descriptor/schedule contracts without gathering any child source.
	///
	/// One step of two phases: local admission with the raw frame and both compiled
	/// streams as common inputs, then the node check on the maximum peak.
	/// # Errors
	/// Rejects any rank's owner, layout, work, compiled stream or simultaneous live bytes.
	#[allow(
		clippy::too_many_lines,
		reason = "Collective construction keeps local validation and common inputs in explicit order"
	)]
	pub fn prepare_matching_lcu_transform<'env>(
		&'env self,
		source: PreparedMatchingLcu<'env, 'comm, 'runtime>,
		response: usize,
		schedule: TransformSchedule,
		limits: TransformExecutionLimits,
	) -> Result<PreparedMatchingLcuTransform<'env, 'comm, 'runtime>> {
		let placement = self.node_placement();
		self.step(Operation::PrepareMatchingLcuTransform, &[], |step| {
			let parts = step.ranks();
			if !std::ptr::eq(source.environment(), self)
				|| source.plan().descriptor() != schedule.descriptor()
			{
				return Err(Error::Value("LCU transform source contract").into());
			}
			step.require_equal(&source.identity().get().to_le_bytes());
			let (_, constructor_work) = counts(&schedule, limits, parts)?;
			let planned = TransformLayout::planned_bytes(
				&schedule,
				size_of::<PreparedMatchingLcuTransform<'_, '_, '_>>(),
			)?;
			let mut reservation = self.resources.reserve(planned)?;
			let mut rank_peak = peak(&self.resources, limits)?;
			let count = source.num_qubits();
			let base = planned
				.checked_sub(mul(
					schedule.descriptor().layout.num_qubits,
					size_of::<[(usize, usize); 2]>(),
				)?)
				.ok_or(Error::Overflow)?;
			let mut vectors = 0;
			let mut remaining = 2usize;
			let one_vector = mul(
				schedule.descriptor().layout.num_qubits,
				size_of::<(usize, usize)>(),
			)?;
			let layout = TransformLayout::new(
				schedule.descriptor(),
				count,
				source.targets(),
				response,
				|bytes| {
					vectors = add(vectors, bytes)?;
					remaining = remaining.checked_sub(1).ok_or(Error::Overflow)?;
					reservation
						.shrink_to(add(add(base, vectors)?, mul(remaining, one_vector)?)?)?;
					peak(&self.resources, limits)?;
					Ok(())
				},
			)?;
			reservation.shrink_to(layout.bytes(
				&schedule,
				size_of::<PreparedMatchingLcuTransform<'_, '_, '_>>(),
			)?)?;
			rank_peak = rank_peak.max(peak(&self.resources, limits)?);
			let executor = ReplayGateExecutor::with_resources(&self.resources, count)?;
			rank_peak = rank_peak.max(peak(&self.resources, limits)?);
			// Complete immutable local validation before streaming the compiled steps.
			for adjoint in [false, true] {
				schedule.visit_steps(adjoint, |event| -> Result<()> {
					let _ = payload(event);
					Ok(())
				})?;
			}
			step.require_equal(&frame(&source, response, &schedule, limits)?);
			step.require_equal_with(|sink| -> Result<()> {
				for adjoint in [false, true] {
					schedule.visit_steps(adjoint, |event| -> Result<()> {
						sink.write_bytes(&payload(event));
						Ok(())
					})?;
				}
				Ok(())
			})?;
			let node_peak = step.agree_max(rank_peak)?;
			placement.admit_node_peak(node_peak, parts)?;
			step.commit((), |(), effect| {
				Ok(PreparedMatchingLcuTransform {
					environment: self,
					source,
					schedule,
					layout,
					executor,
					_reservation: reservation,
					limits,
					id: effect.sequence(),
					constructor_work,
					last_apply_telemetry: None,
				})
			})
		})
	}
}
impl PreparedMatchingLcuTransform<'_, '_, '_> {
	/// Local cumulative matching-routing facts for the most recent apply attempt.
	/// Only full success installs a receipt; apply clears it before preflight.
	/// Standalone `admit_apply` preserves it. Response/projector/PREP/native internal,
	/// constructor, separate coordinator and MPI protocol traffic are excluded.
	#[must_use]
	pub const fn last_apply_telemetry(&self) -> Option<RoutingTelemetry> {
		self.last_apply_telemetry
	}
	#[must_use]
	pub const fn schedule(&self) -> &TransformSchedule {
		&self.schedule
	}
	#[must_use]
	pub const fn source_plan(&self) -> &quest_qsvt::portfolio::LcuPlan {
		self.source.plan()
	}
	#[must_use]
	pub const fn constructor_work(&self) -> usize {
		self.constructor_work
	}
	/// Which transform runs on which register, in which direction and under which
	/// controls, is a common input.
	fn require_invocation(
		&self,
		step: &mut crate::collective::Step<'_, CollectiveEnvironment<'_, '_>>,
		register: &CollectiveRegister<'_, '_, '_>,
		adjoint: bool,
		mask: usize,
		value: usize,
	) -> Result<()> {
		for n in [
			self.id.get(),
			register.identity().get(),
			u64::from(adjoint),
			word(mask)?,
			word(value)?,
		] {
			step.require_equal(&n.to_le_bytes());
		}
		Ok(())
	}
	fn admit_patterns(
		&self,
		register: &CollectiveRegister<'_, '_, '_>,
		adjoint: bool,
		mask: usize,
		value: usize,
	) -> Result<(TransformExecutionResources, [bool; 4])> {
		let placement = self.environment.node_placement();
		let (r, used) = self.environment.step(
			Operation::MatchingLcuTransformAdmit,
			&[],
			|step| -> Result<_> {
				if !std::ptr::eq(register.environment, self.environment)
					|| register.num_qubits() != self.layout.count
				{
					return Err(Error::Value("LCU transform register owner/width").into());
				}
				self.require_invocation(step, register, adjoint, mask, value)?;
				let parts = register.deployment().nodes();
				self.layout.controls(mask, value)?;
				preflight_floor(
					&self.schedule,
					self.limits,
					self.layout.count.get(),
					parts,
					pattern_floor(self.source.plan(), self.layout.count.get())?,
				)?;
				let rank_peak = peak(&self.environment.resources, self.limits)?;
				let node_peak = step.agree_max(rank_peak)?;
				placement.admit_node_peak(node_peak, step.ranks())?;
				let (mut r, used) = dryrun(
					&self.schedule,
					&self.layout,
					self.limits,
					register.deployment().local_amplitudes(),
					parts,
					adjoint,
					mask,
					value,
					pattern_floor(self.source.plan(), self.layout.count.get())?,
					|a, b| {
						let (m, v) = self.layout.query_controls(b, mask, value);
						self.source.validate_apply_locally(register, a, m, v)
					},
					|g| {
						self.executor
							.validate(&register.inner, g)
							.map_err(Into::into)
					},
				)?;
				r.managed_rank_peak_bytes = rank_peak;
				step.commit((r, used), |admitted, _| Ok(admitted))
			},
		)?;
		// Common fixed pattern loop: each source admission is a step of its own.
		for (i, &used) in used.iter().enumerate() {
			if used {
				let (m, v) = self.layout.query_controls(i % 2 != 0, mask, value);
				self.source.admit_apply(register, i / 2 != 0, m, v)?;
			}
		}
		Ok((r, used))
	}
	/// Complete common admission of every source query pattern and response/phase before H.
	/// # Errors
	/// Any rank's local failure, source/node cap or aggregate budget rejects unchanged.
	pub fn admit_apply(
		&self,
		register: &CollectiveRegister<'_, '_, '_>,
		adjoint: bool,
		mask: usize,
		value: usize,
	) -> Result<TransformExecutionResources> {
		self.admit_patterns(register, adjoint, mask, value)
			.map(|(r, _)| r)
	}
	/// Full transform or literal U†, in one native effect; every error or panic after
	/// the commit point aborts the MPI job. Each source query is a nested step.
	/// # Errors
	/// Returns only whole-operation preflight rejections.
	pub fn apply(
		&mut self,
		register: &mut CollectiveRegister<'_, '_, '_>,
		adjoint: bool,
		mask: usize,
		value: usize,
	) -> Result<TransformExecutionResources> {
		self.last_apply_telemetry = None;
		let r = self.admit_apply(register, adjoint, mask, value)?;
		let environment = self.environment;
		let telemetry = environment.step(Operation::MatchingLcuTransformApply, &[], |step| {
			self.require_invocation(step, register, adjoint, mask, value)?;
			step.commit((), |(), _| {
				let mut telemetry = RoutingTelemetry::default();
				let schedule = &self.schedule;
				let layout = &self.layout;
				let source = &mut self.source;
				let executor = &mut self.executor;
				schedule.visit_steps(adjoint, |event| -> Result<()> {
					match event {
						TransformStep::Oracle { adjoint, response } => {
							let (m, v) = layout.query_controls(response, mask, value);
							source.apply(register, adjoint, m, v)?;
							telemetry.source(source.last_apply_telemetry().ok_or(Error::Value(
								"successful LCU source omitted routing telemetry",
							))?);
						}
						TransformStep::Projector {
							left,
							angle,
							response,
						} => {
							layout.phase(
								&mut register.inner,
								left,
								angle,
								response,
								mask,
								value,
							)?;
						}
						_ => layout.response_gates(event, mask, value, |g| {
							executor.apply(&mut register.inner, g).map_err(Into::into)
						})?,
					}
					Ok(())
				})?;
				Ok::<_, crate::qsvt::Error>(telemetry)
			})
		})?;
		self.last_apply_telemetry = Some(telemetry);
		Ok(r)
	}
}
