//! Collective coherent program preparation and execution.
use super::{CollectiveEnvironment, CollectiveRegister};
use crate::collective::{
	ExecutionContext, Operation, Sequence, admission, context::sealed::NativeRegister, payload,
};
use crate::{Error, Executable, Program, Result, RunOutput, preparation::GateRecipeLibrary};

impl<'comm, 'runtime> CollectiveEnvironment<'comm, 'runtime> {
	pub(super) fn prepare_coherent_using(
		&self,
		program: Program<Executable>,
		library: Option<&mut GateRecipeLibrary>,
	) -> Result<PreparedCoherentProgram<'_, 'comm, 'runtime>> {
		self.step(Operation::Prepare, &[], |step| {
			let output_bytes = crate::output_storage::estimated_bytes(program.ssa())?;
			let program_bytes = program
				.resources()
				.ir_bytes
				.checked_add(program.resources().source_bytes)
				.and_then(|n| n.checked_add(output_bytes))
				.ok_or(Error::Overflow)?;
			let program_storage = self.resources.reserve(program_bytes)?;
			let remaining = self
				.resources
				.memory_budget()
				.bytes()
				.saturating_sub(self.resources.allocated_bytes());
			// Reserve all simultaneous scratch before either VM replay. Region storage
			// includes its bind/plan copies; both encoders enforce their own slice.
			let slice = remaining / 4;
			let vm_storage = self.resources.reserve(slice)?;
			let region_storage = self.resources.reserve(slice)?;
			let payload_storage = self.resources.reserve(slice)?;
			let output_storage = self.resources.reserve(slice)?;
			let limits = crate::InterpreterLimits {
				storage_bytes: slice.min(crate::InterpreterLimits::default().storage_bytes),
				..crate::InterpreterLimits::default()
			};
			let plan = program
				.try_coherent_region_with_limits(
					limits,
					quest_compile::language::quantum::program::ProgramLimits::default(),
					slice,
				)?
				.plan()?;
			admission::admit(&plan, step.ranks(), slice)?;
			let output = coherent_output(&program, limits)?;
			payload::require_equal(step, |sink| payload::encode(&plan, slice, sink))?;
			step.require_equal(&crate::output_storage::encode(&output, slice)?);
			drop(output_storage);
			drop(payload_storage);
			drop(vm_storage);
			// Every rank admits over one agreed fingerprint.
			let inputs = self.resources.preparation_inputs()?;
			step.require_equal(&inputs.fingerprint_bytes());
			let admitted = self.resources.admit_plan(plan, &inputs, library)?;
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
					program,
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
	program: Program<Executable>,
	output: RunOutput,
	output_bytes: usize,
	report: crate::PreparationReport,
	_program_storage: crate::environment::Reservation<'env>,
	pub(crate) environment: &'env CollectiveEnvironment<'comm, 'runtime>,
	pub(crate) id: Sequence,
}
impl PreparedCoherentProgram<'_, '_, '_> {
	/// This rank's retained resources, including the structured plan and
	/// common output in addition to the finite region.
	#[must_use]
	pub const fn preparation_report(&self) -> crate::PreparationReport {
		self.report
	}
	#[must_use]
	pub const fn plan(&self) -> &Program<Executable> {
		&self.program
	}
	#[must_use]
	pub const fn prepared_oracle_bodies(&self) -> usize {
		self.inner.prepared_oracle_bodies()
	}
	/// Distinct signed matrix descriptors across direct uses and oracle bodies.
	#[must_use]
	pub const fn prepared_matrix_variants(&self) -> usize {
		self.inner.prepared_matrix_variants()
	}
	/// Physical forward and adjoint pairs allocated on this rank.
	#[must_use]
	pub const fn prepared_matrix_pairs(&self) -> usize {
		self.inner.prepared_matrix_pairs()
	}
	/// The sequence number of the step that prepared this program.
	#[must_use]
	pub const fn identity(&self) -> Sequence {
		self.id
	}
	/// Which prepared program runs on which register is a common input: running
	/// different programs or registers on different ranks is a rejection.
	/// # Errors
	/// A rejection: different prepared/register identities or changed execution
	/// admission on any rank.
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
/// Static coherent admission has already rejected every outcome-dependent effect.
/// Replay classical instructions to retain the common output and step accounting.
fn coherent_output(
	program: &Program<Executable>,
	limits: crate::InterpreterLimits,
) -> Result<RunOutput> {
	use quest_compile::language::vm::{self, QuantumBackend};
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
			program.ssa(),
			program.dispatch(),
			&mut Transcript,
			&vm::RunInputs::default(),
			program.captures(),
		)
		.map_err(|_| Error::Value("static collective program failed classical admission"))
}
