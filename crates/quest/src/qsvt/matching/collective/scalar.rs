//! Independent scalar-transfer verifier for collective matching unitaries (ADR-0002).
use super::PreparedMatching;
use super::transport::{remote_read, remote_write};
use crate::qsvt::{
	Result,
	matching::{MatchingAdmission, staging::RoutingState},
	source_transform::{Controls, part::admit_call},
};
use crate::{
	Register, StateVector,
	collective::{CollectiveRegister, ExecutionContext, MpiCollectiveLane, Operation},
};

impl<'comm, 'runtime> PreparedMatching<'_, 'comm, 'runtime> {
	/// Apply the identical unitary or adjoint one basis state at a time, over scalar
	/// reads and writes: an independent verifier of the fused [`PreparedSource::apply`]
	/// (ADR-0002), in a collective step of its own. A transform never runs it.
	///
	/// Pair requests and replies have fixed bounded storage; coefficient records
	/// remain on their original-source owner, even when state partitions differ.
	/// # Errors
	/// A rejection, as for [`PreparedSource::admit`], with the register unchanged.
	pub fn apply_scalar(
		&mut self,
		register: &mut CollectiveRegister<'_, 'comm, 'runtime>,
		adjoint: bool,
		controls: Controls,
	) -> Result<()> {
		self.environment
			.step(Operation::MatchingApplyScalar, &[], |step| {
				let call = admit_call(self, step, register, adjoint, controls)?;
				step.commit(call, |(_token, admission), effect| {
					let mut lane = effect.lane();
					Ok(self.apply_native(&mut register.inner, &admission.admitted, &mut lane)?)
				})
			})
	}

	fn apply_native(
		&mut self,
		register: &mut Register<'_, StateVector>,
		admitted: &MatchingAdmission<'_>,
		lane: &mut MpiCollectiveLane<'_>,
	) -> crate::Result<()> {
		let (adjoint, controls) = (admitted.adjoint, admitted.controls);
		let rank = self.shard.partition().index();
		let parts = self.shard.partition().count();
		let local = register.deployment().local_amplitudes();
		self.layout.hadamards(register, admitted)?;
		let mut state = RoutingState::stage(register, &mut self.scratch)?;
		let flag = self.layout.flag()?;
		for basis in 0..self.layout.count.dimension() {
			if basis & flag != 0 || basis & controls.mask() != controls.value() {
				continue;
			}
			let system = self.layout.extract(basis, self.layout.system_range())?;
			let color = self.layout.extract(basis, self.layout.color_range())?;
			let processor = system.checked_rem(parts).ok_or(crate::Error::Overflow)?;
			let column = if rank == processor {
				Some(
					self.shard
						.record(color, system)
						.map(|record| record.column())
						.map_err(|_| crate::Error::Value("matching local coefficient"))?,
				)
			} else {
				None
			};
			let routed = column
				.map(|column| self.layout.replace_system(basis, column.destination))
				.transpose()?;
			let input = if adjoint {
				routed
			} else {
				(rank == processor).then_some(basis)
			};
			let first = remote_read(lane, rank, parts, processor, local, &state, input)?;
			let second = remote_read(
				lane,
				rank,
				parts,
				processor,
				local,
				&state,
				input.map(|index| index | flag),
			)?;
			let result = column.map(|column| column.rotate([first, second], adjoint));
			let output = if adjoint {
				(rank == processor).then_some(basis)
			} else {
				routed
			};
			remote_write(
				lane,
				rank,
				parts,
				processor,
				local,
				&mut state,
				output.zip(result.map(|pair| pair[0])),
			)?;
			remote_write(
				lane,
				rank,
				parts,
				processor,
				local,
				&mut state,
				output
					.map(|index| index | flag)
					.zip(result.map(|pair| pair[1])),
			)?;
		}
		state.commit()?;
		self.layout.hadamards(register, admitted)
	}
}
