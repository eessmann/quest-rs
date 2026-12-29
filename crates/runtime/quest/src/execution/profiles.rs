//! Native resources addressed by the verified dispatch publication.
use super::{NativeControls, apply_action, execute_recipe, gate::StaticGate};
use crate::{
	Error, Outcome, Register, RegisterKind, Result,
	error::BackendResult,
	preparation::{ChannelId, Pools, ProfileMatrices, Requests, ResetId},
	values::matrix_buffer,
};
use quest_compile::{
	dispatch_recipe::GateDecomposition,
	language::vm::{
		ChannelRequest, DispatchId, GateRequest, MatrixRequest,
		direct::prepared::{GateBinding, PreparedDispatch},
	},
};

pub(super) mod finite;
pub(super) mod structured;

pub(super) struct FixedGates(Vec<(DispatchId, StaticGate)>);

impl FixedGates {
	pub(super) fn request<'a>(
		requests: &mut Requests<'_>,
		lanes: impl Iterator<Item = (DispatchId, GateRequest<'a>)>,
	) -> Result<Self> {
		let mut fixed = Vec::new();
		for (id, gate) in lanes {
			requests.fixed(StaticGate::operand_bytes(
				gate.targets.len(),
				gate.controls.len(),
			)?)?;
			requests.grow(&mut fixed)?;
			fixed.push((id, StaticGate::prepare(requests, gate, requests.width())?));
		}
		Ok(Self(fixed))
	}

	pub(super) const fn len(&self) -> usize {
		self.0.len()
	}

	pub(super) fn execute<K: RegisterKind>(
		&self,
		register: &mut Register<'_, K>,
		id: DispatchId,
	) -> Result<()> {
		let (_, gate) = self
			.0
			.binary_search_by_key(&id, |(key, _)| *key)
			.ok()
			.and_then(|index| self.0.get(index))
			.ok_or(Error::Value("missing static dispatch"))?;
		gate.execute(register)
	}
}

/// One set of native operands for the entire run, including dynamic CFG gates.
pub(super) struct Operands {
	controls: NativeControls,
	targets: Vec<i32>,
}

impl Operands {
	pub(super) fn request(requests: &mut Requests<'_>) -> Result<Self> {
		let width = requests.width();
		// Phase targets include at most the controls and one other wire.
		let bytes = width
			.checked_mul(const { 4 * size_of::<i32>() + size_of::<usize>() })
			.ok_or(Error::Overflow)?;
		requests.scratch(bytes)?;
		Ok(Self {
			controls: NativeControls::with_capacity(width, false)?,
			targets: matrix_buffer(width)?,
		})
	}

	pub(super) fn wires<K: RegisterKind>(
		&mut self,
		register: &Register<'_, K>,
		wires: impl Iterator<Item = usize>,
	) -> Result<&[i32]> {
		self.targets.clear();
		for wire in wires {
			if self.targets.len() == self.targets.capacity() {
				return Err(Error::Value("target scratch capacity exceeded"));
			}
			self.targets.push(register.check_qubit(wire)?);
		}
		// Scalar matrices and channels are lifted onto an arbitrary wire.
		if self.targets.is_empty() {
			self.targets.push(register.check_qubit(0)?);
		}
		Ok(&self.targets)
	}

	fn matrix<K: RegisterKind>(
		&mut self,
		register: &mut Register<'_, K>,
		pools: &Pools,
		matrices: &ProfileMatrices,
		request: MatrixRequest<'_>,
	) -> Result<()> {
		let controls = request.controls;
		let id = matrices.get(&request)?;
		let wires = request
			.targets
			.iter()
			.copied()
			.chain(controls.iter().map(|control| control.qubit));
		let targets = self.wires(register, wires)?;
		super::execute_matrix(pools.matrix(id)?, register, targets, request.adjoint)
	}

	pub(super) fn gate<K: RegisterKind>(
		&mut self,
		register: &mut Register<'_, K>,
		request: GateRequest<'_>,
		constant: Option<&GateDecomposition>,
	) -> Result<()> {
		if request.targets.is_empty() {
			self.targets.clear();
		} else {
			self.wires(register, request.targets.iter().copied())?;
		}
		self.controls.load(
			request
				.controls
				.iter()
				.map(|control| Ok((register.check_qubit(control.qubit)?, control.positive))),
			self.targets.first().copied(),
		)?;
		if let Some(action) = constant {
			let recipe = action.with_zero_controls(self.controls.zeros.len())?;
			execute_recipe(register, &recipe, &self.targets, &self.controls)
		} else {
			apply_action(register, request.action()?, &self.targets, &self.controls)
		}
	}
}

pub(super) fn channel<K: RegisterKind>(
	register: &mut Register<'_, K>,
	pools: &Pools,
	id: ChannelId,
	targets: &[i32],
) -> Result<()> {
	quest_sys::mix_kraus_map(register.pin(), targets, pools.channel(id)?)
		.context("executing numerical channel")
}

pub(super) fn reset<K: RegisterKind>(
	register: &mut Register<'_, K>,
	pools: &Pools,
	reset: Option<ResetId>,
	qubit: usize,
) -> Result<()> {
	let target = register.check_qubit(qubit)?;
	if register.is_density() {
		let reset = reset.ok_or(Error::Value("missing prepared reset map"))?;
		quest_sys::mix_kraus_map(register.pin(), &[target], pools.reset(reset)?)
			.context("resetting structured density qubit")
	} else {
		if register.measure(qubit)? == Outcome::One {
			register.x(qubit)?;
		}
		Ok(())
	}
}

pub(super) struct PreparedOperations {
	channels: Vec<(usize, ChannelId)>,
	reset: Option<ResetId>,
	dispatch: PreparedDispatch,
	fixed: FixedGates,
	constants: Constants,
	matrices: ProfileMatrices,
	operands: Operands,
}

impl PreparedOperations {
	pub(super) const fn dispatch(&self) -> &PreparedDispatch {
		&self.dispatch
	}

	// A standalone dispatch has no source owner to charge its snapshot.
	#[cfg(test)]
	pub(super) fn request(
		requests: &mut Requests<'_>,
		dispatch: &PreparedDispatch,
	) -> Result<Self> {
		requests.fixed(dispatch.program_bytes())?;
		requests.fixed(dispatch.retained_bytes())?;
		Self::open(requests, dispatch)
	}

	/// Open execution needs every reachable operation of the charged publication.
	pub(super) fn open(requests: &mut Requests<'_>, dispatch: &PreparedDispatch) -> Result<Self> {
		let matrices = ProfileMatrices::request(requests, dispatch.matrices())?;
		let fixed = FixedGates::request(requests, dispatch.fixed_gates())?;
		let constants = Constants::request(requests, dispatch.constant_actions())?;
		let mut channels = Vec::new();
		for (capture, channel) in dispatch.channels() {
			requests.grow(&mut channels)?;
			channels.push((capture, requests.channel(channel)?));
		}
		let reset = dispatch
			.requires_reset()
			.then(|| requests.reset())
			.transpose()?;
		let operands = Operands::request(requests)?;
		Ok(Self {
			dispatch: dispatch.clone(),
			channels,
			reset,
			matrices,
			fixed,
			constants,
			operands,
		})
	}

	pub(super) fn reset<K: RegisterKind>(
		&self,
		register: &mut Register<'_, K>,
		pools: &Pools,
		qubit: usize,
	) -> Result<()> {
		reset(register, pools, self.reset, qubit)
	}

	pub(super) fn channel<K: RegisterKind>(
		&mut self,
		register: &mut Register<'_, K>,
		pools: &Pools,
		request: ChannelRequest<'_>,
	) -> Result<()> {
		let &(_, id) = self
			.channels
			.binary_search_by_key(&request.capture, |(key, _)| *key)
			.ok()
			.and_then(|i| self.channels.get(i))
			.ok_or(Error::Value("missing channel"))?;
		let targets = self
			.operands
			.wires(register, request.targets.iter().copied())?;
		channel(register, pools, id, targets)
	}

	pub(super) fn matrix<K: RegisterKind>(
		&mut self,
		register: &mut Register<'_, K>,
		pools: &Pools,
		request: MatrixRequest<'_>,
	) -> Result<()> {
		self.operands
			.matrix(register, pools, &self.matrices, request)
	}

	pub(super) const fn fixed_lanes(&self) -> usize {
		self.fixed.len()
	}

	pub(super) fn gate<K: RegisterKind>(
		&mut self,
		register: &mut Register<'_, K>,
		id: Option<DispatchId>,
		request: GateRequest<'_>,
	) -> Result<()> {
		let binding = match id {
			None => GateBinding::Dynamic,
			Some(id) => match self
				.dispatch
				.binding(id)
				.ok_or(Error::Value("foreign dispatch publication"))?
			{
				GateBinding::Fixed => return self.fixed.execute(register, id),
				binding => binding,
			},
		};
		self.constants
			.gate(&mut self.operands, register, &binding, request)
	}
}

enum Constants {
	All(Vec<[GateDecomposition; 2]>),
	// Positive visits can omit arbitrary earlier actions. Keep each
	// original index beside its pair, in publication order.
	#[cfg(all(feature = "mpi", quest_native_mpi))]
	Active(Vec<(usize, [GateDecomposition; 2])>),
}

impl Constants {
	fn request(requests: &mut Requests<'_>, actions: &[quest_compile::GateAction]) -> Result<Self> {
		requests.fixed(
			actions
				.len()
				.checked_mul(size_of::<[GateDecomposition; 2]>())
				.ok_or(Error::Overflow)?,
		)?;
		let mut constants = matrix_buffer(actions.len())?;
		for action in actions {
			constants.push(requests.gate_pair(action)?);
		}
		Ok(Self::All(constants))
	}

	fn gate<K: RegisterKind>(
		&self,
		operands: &mut Operands,
		register: &mut Register<'_, K>,
		binding: &GateBinding,
		request: GateRequest<'_>,
	) -> Result<()> {
		let constant = match binding {
			GateBinding::Dynamic => None,
			GateBinding::Constant(index) => {
				let [forward, adjoint] = match self {
					Self::All(actions) => actions.get(*index),
					#[cfg(all(feature = "mpi", quest_native_mpi))]
					Self::Active(actions) => actions
						.binary_search_by_key(index, |(i, _)| *i)
						.ok()
						.and_then(|i| actions.get(i))
						.map(|(_, pair)| pair),
				}
				.ok_or(Error::Value("missing constant action"))?;
				Some(if request.inverse { adjoint } else { forward })
			}
			GateBinding::Fixed => return Err(Error::Value("fixed gate in a routine")),
		};
		operands.gate(register, request, constant)
	}
}

#[cfg(test)]
pub(super) mod tests;
