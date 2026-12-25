//! Collective coherent program preparation and execution for finalized publications.
use super::{CollectiveEnvironment, CollectiveRegister};
use crate::collective::{
	ExecutionContext, Operation, Sequence, admission, context::sealed::NativeRegister, payload,
};
use crate::{Error, Executable, Program, Result, RunOutput, preparation::GateRecipeLibrary};
use quest_compile::{
	DeploymentKind, DeploymentSnapshot, FusedRegion, LanguageError, PassClaim, ScopedClaim,
	TargetProgram, TargetRegion,
	language::{
		classical::ScalarValue,
		ssa,
		vm::{self, QuantumBackend},
	},
};

mod sealed {
	pub trait Sealed {}
}

/// Sealed trait implemented strictly for finalized executable publications:
/// `Program<Executable>`, `TargetProgram`, `TargetRegion`, and `FusedRegion`.
pub trait CoherentPreparable: sealed::Sealed {
	#[doc(hidden)]
	fn into_coherent_input(self) -> std::result::Result<CoherentInput, LanguageError>;
}

#[doc(hidden)]
#[allow(clippy::large_enum_variant)]
pub enum CoherentInput {
	Portable(Program<Executable>),
	Target(TargetProgram),
	Fused(FusedRegion),
}

impl sealed::Sealed for Program<Executable> {}
impl CoherentPreparable for Program<Executable> {
	fn into_coherent_input(self) -> std::result::Result<CoherentInput, LanguageError> {
		Ok(CoherentInput::Portable(self))
	}
}

impl sealed::Sealed for TargetProgram {}
impl CoherentPreparable for TargetProgram {
	fn into_coherent_input(self) -> std::result::Result<CoherentInput, LanguageError> {
		Ok(CoherentInput::Target(self))
	}
}

impl sealed::Sealed for TargetRegion {}
impl CoherentPreparable for TargetRegion {
	fn into_coherent_input(self) -> std::result::Result<CoherentInput, LanguageError> {
		Ok(CoherentInput::Target(self.into_target_program()?))
	}
}

impl sealed::Sealed for FusedRegion {}
impl CoherentPreparable for FusedRegion {
	fn into_coherent_input(self) -> std::result::Result<CoherentInput, LanguageError> {
		Ok(CoherentInput::Fused(self))
	}
}

fn claim_tag(claim: Option<&ScopedClaim>) -> u8 {
	match claim.map(ScopedClaim::kind) {
		None => 0,
		Some(PassClaim::Unchanged) => 1,
		Some(PassClaim::ExactAlgebra) => 2,
		Some(PassClaim::ExactReplayed) => 3,
		Some(PassClaim::LocalCertified) => 4,
		Some(PassClaim::GlobalCertified) => 5,
		Some(PassClaim::NumericalRounding) => 6,
	}
}

fn deployment_tag(
	deployment: Option<DeploymentSnapshot>,
	claim: Option<&ScopedClaim>,
) -> Result<[u8; 32]> {
	let mut bytes = [0u8; 32];
	if let Some(d) = deployment {
		bytes[0] = 1;
		bytes[1] = u8::from(d.kind() == DeploymentKind::DensityMatrix);
		bytes[2] = u8::from(d.gpu());
		bytes[3] = u8::from(d.distributed());
		bytes[4] = u8::from(d.multithreaded());
		bytes[8..16].copy_from_slice(
			&u64::try_from(d.width())
				.map_err(|_| Error::Overflow)?
				.to_le_bytes(),
		);
		bytes[16..24].copy_from_slice(
			&u64::try_from(d.nodes())
				.map_err(|_| Error::Overflow)?
				.to_le_bytes(),
		);
		bytes[24..32].copy_from_slice(&d.local_amplitudes().to_le_bytes());
	}
	bytes[5] = claim_tag(claim);
	Ok(bytes)
}

fn validate_rank_deployment(
	resources: &crate::environment::RuntimeResources,
	required: Option<DeploymentSnapshot>,
	rank: usize,
	ranks: usize,
) -> Result<()> {
	let Some(required) = required else {
		return Ok(());
	};
	let caps = resources.capabilities();
	if required.kind() != DeploymentKind::StateVector
		|| required.gpu() != caps.gpu
		|| required.distributed() != caps.distributed
		|| required.multithreaded() != caps.multithreaded
		|| required.nodes() != ranks
		|| required.rank() != rank
	{
		return Err(Error::DeploymentMismatch {
			reason: "rank deployment differs from target publication deployment",
		});
	}
	Ok(())
}

impl<'comm, 'runtime> CollectiveEnvironment<'comm, 'runtime> {
	#[allow(clippy::too_many_lines)]
	pub(super) fn prepare_coherent_using(
		&self,
		input: CoherentInput,
		library: Option<&mut GateRecipeLibrary>,
	) -> Result<PreparedCoherentProgram<'_, 'comm, 'runtime>> {
		self.step(Operation::Prepare, &[], |step| {
			let (required_deployment, claim, portable_plan, fused_program, target_owned) =
				match input {
					CoherentInput::Portable(program) => (None, None, Some(program), None, None),
					CoherentInput::Target(target) => {
						let deployment = target.deployment();
						let claim = *target.claim();
						validate_rank_deployment(
							&self.resources,
							Some(deployment),
							step.rank(),
							step.ranks(),
						)?;
						(Some(deployment), Some(claim), None, None, Some(target))
					}
					CoherentInput::Fused(fused) => {
						let exec = quest_compile::__compile_fused_for_runtime(&fused)?;
						(None, None, None, Some(exec), None)
					}
				};
			// Rank-invariant target metadata must match across every participating rank.
			step.require_equal(&deployment_tag(required_deployment, claim.as_ref())?);

			let (ssa_ref, dispatch_ref, captures_ref, resources_info) =
				if let Some(ref target) = target_owned {
					let view = target.as_target_plan();
					(view.ssa, view.dispatch, view.captures, view.resources)
				} else if let Some(ref fused) = fused_program {
					(
						&fused.ssa,
						&fused.dispatch,
						fused.captures.as_ref(),
						fused.resources,
					)
				} else if let Some(ref program) = portable_plan {
					(
						program.ssa(),
						program.dispatch(),
						program.captures(),
						program.resources(),
					)
				} else {
					return Err(Error::Value("missing coherent program input"));
				};
			let output_bytes = crate::output_storage::estimated_bytes(ssa_ref)?;
			let program_bytes = resources_info
				.ir_bytes
				.checked_add(resources_info.source_bytes)
				.and_then(|n| n.checked_add(output_bytes))
				.ok_or(Error::Overflow)?;
			let program_storage = self.resources.reserve(program_bytes)?;
			let remaining = self
				.resources
				.memory_budget()
				.bytes()
				.saturating_sub(self.resources.allocated_bytes());
			let slice = remaining / 4;
			let vm_storage = self.resources.reserve(slice)?;
			let region_storage = self.resources.reserve(slice)?;
			let payload_storage = self.resources.reserve(slice)?;
			let output_storage = self.resources.reserve(slice)?;
			let limits = crate::InterpreterLimits {
				storage_bytes: slice.min(crate::InterpreterLimits::default().storage_bytes),
				..crate::InterpreterLimits::default()
			};
			let plan = if let Some(ref target) = target_owned {
				target
					.try_coherent_region_with_limits(
						limits,
						quest_compile::language::quantum::program::ProgramLimits::default(),
						slice,
					)?
					.plan()?
			} else if let Some(ref fused) = fused_program {
				fused
					.try_coherent_region_with_limits(
						limits,
						quest_compile::language::quantum::program::ProgramLimits::default(),
						slice,
					)?
					.plan()?
			} else if let Some(ref program) = portable_plan {
				program
					.try_coherent_region_with_limits(
						limits,
						quest_compile::language::quantum::program::ProgramLimits::default(),
						slice,
					)?
					.plan()?
			} else {
				return Err(Error::Value("missing coherent program input"));
			};
			admission::admit(&plan, step.ranks(), slice)?;
			let output = coherent_output(ssa_ref, dispatch_ref, captures_ref, limits)?;
			payload::require_equal(step, |sink| payload::encode(&plan, slice, sink))?;
			step.require_equal(&crate::output_storage::encode(&output, slice)?);
			drop(output_storage);
			drop(payload_storage);
			drop(vm_storage);
			let inputs = self.resources.preparation_inputs()?;
			step.require_equal(&inputs.fingerprint_bytes());
			let admitted = self.resources.admit_plan_with_deployment(
				plan,
				&inputs,
				library,
				required_deployment,
			)?;
			let mut report = admitted.preparation_report();
			report.retained_bytes = report
				.retained_bytes
				.checked_add(program_bytes)
				.ok_or(Error::Overflow)?;
			admission::agree_matrix_pairs(step, &admitted);
			step.commit(admitted, |admitted, effect| {
				let inner = admitted.materialize()?;
				drop(region_storage);
				Ok(PreparedCoherentProgram {
					inner,
					portable_plan,
					required_deployment,
					claim,
					output,
					output_bytes,
					report,
					_program_storage: program_storage,
					environment: self,
					id: effect.sequence(),
				})
			})
		})
	}
}

/// Immutable coherent plan and native caches borrowing their collective owner.
pub struct PreparedCoherentProgram<'env, 'comm, 'runtime> {
	inner: crate::execution::PreparedRegion<'env>,
	portable_plan: Option<Program<Executable>>,
	required_deployment: Option<DeploymentSnapshot>,
	claim: Option<ScopedClaim>,
	output: RunOutput,
	output_bytes: usize,
	report: crate::PreparationReport,
	_program_storage: crate::environment::Reservation<'env>,
	pub(crate) environment: &'env CollectiveEnvironment<'comm, 'runtime>,
	pub(crate) id: Sequence,
}
impl PreparedCoherentProgram<'_, '_, '_> {
	#[must_use]
	pub const fn preparation_report(&self) -> crate::PreparationReport {
		self.report
	}
	/// Target deployment pinned by this prepared publication, if any.
	#[must_use]
	pub const fn target_deployment(&self) -> Option<DeploymentSnapshot> {
		self.required_deployment
	}
	/// Optimization claim carried by this prepared publication, if any.
	#[must_use]
	pub const fn claim(&self) -> Option<&ScopedClaim> {
		self.claim.as_ref()
	}
	/// Original portable `Program<Executable>`, present ONLY for portable inputs.
	#[must_use]
	pub const fn portable_plan(&self) -> Option<&Program<Executable>> {
		self.portable_plan.as_ref()
	}
	#[must_use]
	pub const fn prepared_oracle_bodies(&self) -> usize {
		self.inner.prepared_oracle_bodies()
	}
	#[must_use]
	pub const fn prepared_matrix_variants(&self) -> usize {
		self.inner.prepared_matrix_variants()
	}
	#[must_use]
	pub const fn prepared_matrix_pairs(&self) -> usize {
		self.inner.prepared_matrix_pairs()
	}
	#[must_use]
	pub const fn identity(&self) -> Sequence {
		self.id
	}
	/// Which prepared program runs on which register is a common input: running
	/// different programs or registers on different ranks is a rejection.
	/// # Errors
	/// A rejection: different prepared/register identities, deployment mismatch,
	/// or changed execution admission on any rank.
	pub fn run(&mut self, register: &mut CollectiveRegister<'_, '_, '_>) -> Result<RunOutput> {
		let environment = self.environment;
		environment.step(Operation::Run, &[], |step| {
			step.require_equal(&self.id.get().to_le_bytes());
			step.require_equal(&register.id.get().to_le_bytes());
			let token = self
				.inner
				.admit_run(register.shape(), &environment.resources.fingerprint()?)?;
			let output_storage = environment.resources.reserve(self.output_bytes)?;
			step.commit((token, output_storage), |(token, _output_storage), _| {
				self.inner.run_admitted(&mut register.inner, &token)?;
				Ok(self.output.clone())
			})
		})
	}
}

fn coherent_output(
	ssa: &ssa::VerifiedProgram,
	dispatch: &vm::PreparedDispatch,
	captures: &[ScalarValue],
	limits: crate::InterpreterLimits,
) -> Result<RunOutput> {
	struct Transcript;
	impl QuantumBackend for Transcript {
		type Error = Error;
		const PAYLOAD: Option<vm::PayloadHandler<Self>> = Some(|_, _, _| Ok(()));
		const ORACLE: Option<vm::OracleHandler<Self>> = Some(|_, _| Ok(()));

		fn apply_gate(&mut self, _: vm::GateRequest<'_>) -> Result<()> {
			Ok(())
		}
		fn measure(&mut self, _: usize) -> Result<bool> {
			Err(Error::Unsupported("collective measurement"))
		}
		fn reset(&mut self, _: usize) -> Result<()> {
			Err(Error::Unsupported("collective reset"))
		}
		fn barrier(&mut self, _: &[usize]) -> Result<()> {
			Ok(())
		}
	}
	vm::Interpreter::new(limits)
		.run_prepared(
			ssa,
			dispatch,
			&mut Transcript,
			&vm::RunInputs::default(),
			captures,
		)
		.map_err(|_| Error::Value("static collective program failed classical admission"))
}
