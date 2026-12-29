//! ADR-0004: one compiler-checked enum names every collective operation.
#![cfg_attr(
	not(all(feature = "mpi", quest_native_mpi)),
	expect(dead_code, reason = "only the MPI handshake encodes operations")
)]

macro_rules! operations {
	($($(#[$meta:meta])* $name:ident,)* @tests $($test:ident,)*) => {
		/// Every collective operation of `quest`, `quest-cfd` and `quest-qsvt-cli`.
		///
		/// The handshake compares the variant, so no two operations can share an
		/// identity, and a job abort's log line prints the variant's name. Every rank
		/// must run a build of the same source revision: the encoding is only stable
		/// within one revision. This is documented, not checked.
		#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
		pub enum Operation {
			$($(#[$meta])* $name,)*
			$(#[cfg(test)] $test,)*
		}
		impl Operation {
			const ALL: &[Self] = &[
				$(Self::$name,)*
				$(#[cfg(test)] Self::$test,)*
			];
		}
	};
}

operations! {
	// Owners: bootstrap and teardown.
	/// `MpiRuntime::world`, a step on the runtime's own coordination context.
	World,
	/// Opening the world without application messaging for a scoped job.
	OpenJob,
	/// Dropping the `MpiRuntime`, whose effect is `MPI_Finalize`.
	DropRuntime,
	/// `MpiCommunicator::duplicate`, a step on the parent.
	Duplicate,
	/// `MpiCommunicator::split`, a step on the parent.
	Split,
	/// `MpiCommunicator::split_power_of_two`, a step on the parent.
	SplitPowerOfTwo,
	/// `MpiCommunicator::shared_memory_topology`.
	SharedMemoryTopology,
	/// Dropping an `MpiCommunicator`.
	DropCommunicator,
	/// `CollectiveEnvironmentBuilder::build`.
	BuildEnvironment,
	/// Dropping a `CollectiveEnvironment`, whose effect finalizes `QuEST`.
	DropEnvironment,
	// quest::collective
	/// Select the placement and check common node limits on the world.
	SelectGroup,
	/// Run the job's root writer between entry and outcome agreements.
	ReportOnRoot,
	/// Agree on the driver's result before releasing job resources.
	FinishJob,
	ReserveExternalBytes,
	StateVector,
	StateVectorLocal,
	Prepare,
	WriteLocalAmplitudes,
	ReadLocalAmplitudes,
	InitZero,
	InitPlus,
	InitPureFromRoot,
	TotalProbability,
	Probability,
	Project,
	Run,
	// quest::distributed_constraints
	GenerateConstraintShard,
	PrepareConstraintChart,
	ChartLiftNull,
	ChartLowerVelocity,
	ChartProjectForceToNull,
	ChartConstraintValues,
	ChartLiftConstraints,
	ChartMultipliersFromForce,
	ChartMultiplierForce,
	// quest::qsvt
	QsvtPrepareTransform,
	QsvtRun,
	QsvtCondition,
	QsvtPrepareOverlap,
	QsvtRunOverlap,
	// quest::qsvt::amplitude_preparation
	GenerateAmplitudeShard,
	PrepareAmplitudes,
	AmplitudeVisit,
	AmplitudeAdmitApply,
	AmplitudeApply,
	// quest::qsvt::matching
	PrepareMatching,
	MatchingAdmit,
	MatchingApply,
	MatchingApplyScalar,
	/// The sparse matching producer: `produce_matching` and its store variant.
	ProduceMatching,
	// quest::qsvt::source_transform
	PrepareSourceTransform,
	SourceTransformAdmit,
	SourceTransformApply,
	// quest::qsvt::replay_native
	ReplayExecutor,
	Replay,
	// quest::qsvt::persisted_matching
	PublishMatching,
	LoadMatching,
	PreparePersistedMatching,
	// quest::qsvt::matching_lcu
	PrepareMatchingLcu,
	MatchingLcuAdmit,
	MatchingLcuApply,
	// quest-cfd physical space
	PhysicalSourcePrepare,
	PhysicalForcePrepare,
	PhysicalForceAdmit,
	PhysicalForceDrift,
	PhysicalForceHalo,
	PhysicalPressureAdmit,
	PhysicalPressureMean,
	PhysicalPressureCheck,
	PhysicalTimePrepare,
	PhysicalTimeBuffer,
	PhysicalTimeValidate,
	PhysicalTimeAdmit,
	PhysicalTimeDrift,
	PhysicalTimeHalo,
	PhysicalTimePressureAdmit,
	PhysicalTimePressureCheck,
	// quest-cfd box KvN history
	BoxHistoryHorizon,
	BoxHistorySource,
	BoxHistoryCapacity,
	BoxHistoryRecipe,
	BoxHistoryPoint,
	BoxHistoryRow,
	BoxHistoryScalar,
	BoxHistoryEntry,
	BoxHistorySpool,
	BoxHistorySpoolCapacity,
	BoxHistorySpoolRow,
	BoxHistorySpoolRowCapacity,
	BoxHistorySpoolRowCommit,
	BoxHistorySpoolFinish,
	// quest-cfd distributed history
	HistoryAdmit,
	HistorySource,
	HistoryPolynomial,
	HistoryOwner,
	HistoryFinish,
	HistoryRegister,
	HistoryInitializeRhs,
	HistoryReadoutAdmit,
	HistoryReadoutChunk,
	HistoryReadout,
	ProbabilityAdmit,
	ProbabilityChunk,
	ProbabilitySums,
	ProbabilityReplay,
	TemporalAdmit,
	TemporalBudget,
	TemporalBranchStart,
	TemporalBranchChunk,
	TemporalBranches,
	TemporalScale,
	TemporalProject,
	// quest-qsvt-cli distributed application
	CliWorkers,
	CliRead,
	CliBroadcast,
	CliDecode,
	CliConstruct,
	CliEmbedding,
	/// The `mpi_large_count` example's checked chunked-transport probe.
	TransportProbe,
	/// Collectively retire a job-owned register.
	ReleaseRegister,
	/// Collectively retire a job-owned coherent plan.
	ReleasePlan,
	// Test-only operations follow all normal operation codes.
	@tests
	ReadAmplitude,
	ReadColumn,
	InitBasis,
	InitSuperposition,
	CheckExamples,
}

impl Operation {
	/// This variant's position in [`Operation::ALL`], which is its declaration order.
	pub(crate) fn code(self) -> u64 {
		Self::ALL
			.iter()
			.position(|candidate| *candidate == self)
			.and_then(|index| u64::try_from(index).ok())
			.unwrap_or(u64::MAX)
	}
	pub(crate) fn from_code(code: u64) -> Option<Self> {
		Self::ALL.get(usize::try_from(code).ok()?).copied()
	}
}
