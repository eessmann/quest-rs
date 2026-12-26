# Domain import migration guide

Tickets [#88]–[#94] under [#87] reorganized all five core circuit and solver
crates into domain directories, removed redundant forwarding modules, curated
the everyday `quest` compiler surface, and preserved macro expansion through
renamed dependencies. Following [ADR 0001](adr/0001-no-compatibility-shims.md),
retired paths were removed rather than kept as compatibility shims. See
[ADR 0023](adr/0023-schedule-bounded-beam-search-and-organize-crate-domains.md)
for the rationale behind these boundaries and the bounded beam scheduler.

[#87]: https://github.com/eessmann/quest-rs/issues/87
[#88]: https://github.com/eessmann/quest-rs/issues/88
[#94]: https://github.com/eessmann/quest-rs/issues/94

## At a glance

| Crate | Common crate-root exports | Specialist domain directories | Notable retired paths |
| --- | --- | --- | --- |
| `quest-language` | `Angle`, `BoundAngleTarget`, `ParameterId`, `Diagnostic`, `DiagnosticCause`, `DiagnosticCode`, `Stage`, `GateKind`, `MatrixPolicy`, `NumericalOperator`, `QuantumPayload`, `SourceError`, `SourceId`, `SourceMap`, `SourceSnapshot`, `SourceSpan` | `angle`, `classical`, `diagnostic`, `gates`, `matrix`, `pauli`, `payload`, `qasm`, `quantum`, `rational`, `semantic`, `source`, `ssa`, `symbolic`, `syntax`, `vm` | Root glob re-exports from `gates`, `source`, `diagnostic`, and `render`; flat `angle.rs`, `diagnostic.rs`, `gates.rs`, `matrix.rs`, `payload.rs`, `rational.rs`, `source.rs`, `render.rs`, `quantum/model.rs`, `quantum/program.rs`, `ssa/verify.rs` |
| `quest-compile` | `BeamOptions`, `BeamReport`, `ProgramBuilder`, `CompilerError`, `LanguageError`, `OracleExport`, `Angle`, `BoundAngleTarget`, `ParameterId`, `MatrixPolicy`, `NumericalOperator`, `UnitaryAdmission`, `UnitaryEvidence`, `QuantumPayload`, `Error`, `Result`, `OracleBuilder`, `OracleFragment`, `OracleTolerance`, `RBig`, typed builder markers, provenance, model/program/optimizer/structured/pass re-exports, `prelude`, `circuit!`, `circuit_file!`, and feature-gated worker/synthesis types | `beam` (private), `builder` (private), `classical`, `diagnostics` (private), `dispatch_recipe`, `generator` (private), `optimize` (private), `optimizer` (`workers`), `optimizer_contracts` (private), `oracle` (private), `structured` (private), `workers` (private); re-exported modules `language` (`quest_language`) and `qasm` (`quest_language::qasm`) | Flat `error.rs`, `matrix.rs`, and `workers.rs` forwarding modules; wildcard `workers::*` re-export replaced by explicit public exports (`ZxPasses`, `ExactRegionCertificate`, `RotationCertificate`, `RotationSynthesisPasses`, `SkippedCandidate`, `SynthesisReport`, `WorkerError`, `ZxReport`) |
| `quest` (`quest-rs`) | Runtime owners (`Environment`, `EnvironmentBuilder`, `EnvironmentView`, `Capabilities`, `ExecutionMode`, `StateVector`, `DensityMatrix`, `Register`, `RegisterDeployment`, `RegisterKind`, `PreparedProgram`, `SampleResult`, `PreparationReport`, `Error`, `Result`, `StructuredExecutionError`, `MemoryBudget`, `Outcome`, `Probability`, `QubitCount`, `Shots`, `faer`, `Complex64`), VM inputs/outputs, curated everyday compiler/optimizer/pass types, `prelude`, `circuit!`, `circuit_file!`, and feature-gated worker exports | `collective`, `distributed_constraints` (`mpi` + `quest_native_mpi`), `native_admission`, `preparation`, `qsvt` (`qsvt` feature) | `pub use quest_compile::*;` wildcard; flat `environment.rs`, `error.rs`, `execution.rs`, `native_admission.rs`, `output_storage.rs`, `preparation.rs`, `distributed_constraints.rs`, `collective/environment.rs`, `collective/step.rs`, `preparation/oracle.rs`, `qsvt/amplitude_preparation.rs`, `qsvt/matching.rs`, `qsvt/persisted_matching.rs`, `qsvt/source_transform.rs` |
| `quest-qsvt` | `Complex64`, `MatrixPolicy`, `OracleFragment`, `Error`, `Result`, `NumericalPolicy` | `analysis`, `canonical`, `encoding`, `matching`, `matching_directory`, `materialize`, `portfolio`, `reciprocal`, `replay`, `state_preparation`, `structured`, `transform` | Root re-exports of encoding, matching, materialization, Pauli, replay, structured, and transform types; retired `owned_replay`, `pauli`, `matrix`, and `replay_transform` module paths; flat `analysis.rs`, `canonical.rs`, `encoding.rs`, `matching.rs`, `materialize.rs`, `replay.rs`, `structured.rs`, `transform.rs` |
| `quest-cfd` | `CfdError` only | `cases`, `configuration_space`, `geometry`, `histories`, `lift`, `lifting`, `physical_space`, `polynomial`, `readout`, `resources`, `solve` | Root glob re-exports from `bdm`, `configuration_space`, `histories`, `lifting`, and `readout`; retired root modules `bdm`, `box_geometry`, `burgers`, `cavity_observations`, `constructed_resources`, `cylinder`, `cylinder_high_order`, `kdv`, `observations`, `physical_model`, `reference_rk4`, `simplex`, and `storage` |

## Per-crate migration details

### `quest-language`

Common entry types stay at the crate root. Specialist gate-definition,
diagnostic-rendering, matrix, payload, angle, rational, source, quantum, SSA,
and VM types live under their domain directories:

- `quest_language::diagnostic::render_plain` (with `codespan-reporting`)
  replaces the old crate-root `render_plain` glob re-export.
- `quest_language::gates::*` holds specialist gate definitions; `GateKind`
  remains at the crate root.
- `quest_language::source::*` holds specialist source helpers; `SourceError`,
  `SourceId`, `SourceMap`, `SourceSnapshot`, and `SourceSpan` remain at the
  crate root.
- `quest_language::matrix`, `payload`, `angle`, and `rational` are standalone
  domain modules without forwarding aliases through `quantum`.
- `quest_language::pauli` holds `Pauli`, `PauliString`, `PauliSum`, and
  `PauliSumLimits`. The compiler exposes the same module through `language`.
- `quantum::model`, `quantum::program`, and `ssa::verify` are now module
  directories organized by invariant; their public imports remain unchanged.

### `quest-compile`

`quest-compile` remains the canonical home for specialist compiler modules,
including `language` (`quest_language`), `qasm` (`quest_language::qasm`), `classical`,
and `dispatch_recipe`.

- Preserved optimizer and standalone pass APIs stay at the crate root and in
  `quest_compile::prelude`: `Optimizer`, `OptimizerInput`, `OptimizerSnapshot`,
  `OptimizationOptions`, `OptimizationOutcome`, `OptimizationLimits`,
  `OptimizationTarget`, `BudgetLedger`, `BeamOptions`, `BeamReport`,
  `ExactPasses`, `LinearPasses`, `ParityPasses`, `BoundParityPasses`,
  `NumericalPasses`, `TerminalPasses`, `OracleExport`, `RotationSynthesisPasses`
  (`synthesis` or `workers`), and `ApproximateBeamPasses`,
  `MeetInTheMiddlePasses`, `ZxPasses` (`workers`).
- With `workers` enabled, `BeamWorkerFamily`, `BeamWorkerDisposition`, and
  `BeamWorkerTraceEntry` are exported at the crate root (and re-exported by
  `quest`). `BeamReport::worker_trace()` exposes the bounded ordered trace of
  dispatched worker requests without allocating when no worker client is passed.
- The redundant `matrix` forwarding module was removed; matrix types come from
  `quest_language::matrix` and are re-exported explicitly at the root.
- `error.rs` was folded into `diagnostics` alongside `LanguageError`.

### `quest` (`quest-rs`)

The wildcard `pub use quest_compile::*;` was replaced with a deliberate
everyday surface covering circuit construction, optimizer runs, standalone
passes, diagnostics, and execution:

- **Kept on `quest`**: `Angle`, `ApproximationMode`, `BeamOptions`,
  `BeamReport`, `BoundParityPasses`, `BoundRegion`, `BudgetLedger`,
  `CompilerError`, `Constructed`, `Control`, `ControlState`, `CostProfile`,
  `DeploymentKind`, `DeploymentSnapshot`, `ExactOptions`, `ExactPasses`,
  `Executable`, `FusionOptions`, `FusionStatus`, `Gate`, `LanguageError`,
  `LinearOptions`, `LinearPasses`, `Lowered`, `MatrixPolicy`, `NativeWeights`,
  `NumericalOperator`, `NumericalPasses`, `OptimizationLimits`,
  `OptimizationOptions`, `OptimizationOutcome`, `OptimizationTarget`,
  `Optimizer`, `OptimizerInput`, `OptimizerSnapshot`, `OracleBuilder`,
  `OracleExport`, `OracleFragment`, `ParameterId`, `ParityOptions`,
  `ParityPasses`, `PassClaim`, `Program`, `ProgramBuilder`, `QuantumRegion`,
  `QuantumRegionBuilder`, `RBig`, `RegionPlan`, `RotationSynthesisPasses`,
  `ScopedClaim`, `SimulatorProfile`, `StopReason`, `StructuredQuantumOptions`,
  `SynthesisReport`, `TargetForecast`, `TerminalOptions`, `TerminalOutcome`,
  `TerminalPasses`, `TerminalReport`, `TerminalStatus`, `Verified`,
  `WorkerError`, `certified`, `circuit`, `circuit_file`, `prelude`, plus
  `ClassicalValue`, `InterpreterLimits`, `RunInputs`, `RunOutput`, and (with
  `workers`) `ApproximateBeamPasses`, `BeamCertificate`, `BeamMitmStatus`,
  `BeamWorkerDisposition`, `BeamWorkerFamily`, `BeamWorkerTraceEntry`,
  `MeetInTheMiddlePasses`, `ZxPasses`, `ZxReport`, and `optimizer`.
- **Moved to `quest-compile` only**: specialist modules
  `quest_compile::language`, `quest_compile::qasm`, `quest_compile::classical`,
  `quest_compile::dispatch_recipe`, AST/SSA internals, low-level pass detail
  types, and artifact helpers. Depend on `quest-compile` directly when you need
  those specialist interfaces.
- **Preparation API**: `quest::preparation` is now public and exports the
  preparation reuse interface:
  ```rust,ignore
  use quest::preparation::{
      GateRecipeLibrary, GateRecipeStorage, PreparationReport, RecipeLimits,
  };
  ```
  `PreparationReport` is also re-exported at the `quest` crate root.
- **Domain directories**: `collective`, `distributed_constraints`,
  `environment`, `error`, `execution`, `native_admission`, `output_storage`,
  `preparation`, and `qsvt` are organized as domain directories.

### `quest-qsvt`

Only `Complex64`, `MatrixPolicy`, `OracleFragment`, `Error`, `Result`, and
`NumericalPolicy` remain at the crate root. Import every other item from its
domain module:

| Previous root or retired path | New canonical module |
| --- | --- |
| `quest_qsvt::Canonical` | `quest_qsvt::canonical::Canonical` |
| `EncodingBuilder`, `DenseEncodingBuilder`, `LogicalSpace`, `Left`, `Right`, `OperandLayout`, `Projection`, `ProjectorKind`, etc. | `quest_qsvt::encoding::*` |
| `PauliDecomposition`, `PauliLimits`, `decompose_pauli` (formerly `pauli`) | `quest_qsvt::encoding::*` |
| `MatchingEncoding`, `MatchingHeader`, `MatchingShard`, `FrozenMatchingRecord`, `CyclicPartition`, `record_fingerprint`, etc. | `quest_qsvt::matching::*` |
| `MatchingDirectory`, `ShardDirectory`, `OrderedRecord`, `ReplayLimits`, `ReplayStatistics` | `quest_qsvt::matching_directory::*` |
| `materialize_oracle`, `materialize_program` | `quest_qsvt::materialize::*` |
| `CompactProjector`, `EncodingDescriptor`, `EncodingErrors`, `EncodingLayout`, `ReplayEncoding`, `replay_reference` (formerly `owned_replay`) | `quest_qsvt::replay::*` |
| `ReplayGate`, `ReplayKind` | `quest_qsvt::replay::*` |
| `TransformSchedule`, `TransformStep`, `ReplayTransform` (formerly `replay_transform`) | `quest_qsvt::replay::*` |
| `ShiftRegister`, `TensorShiftEncoding`, `StructuredStencilEncoding`, `StructuredStencilTerm` | `quest_qsvt::structured::*` |
| `TransformBuilder`, `ValidatedTransform`, `StandardRecipe`, `CertifiedStandardRecipe`, `GeneralizedRecipe`, `RouteTarget`, `RouteResponse`, etc. | `quest_qsvt::transform::*` |

For `d` returned by `decompose_pauli`, use `d.dimension()` for the original
matrix dimension and `d.h()` and `d.k()` for the exact Pauli sums in the
zero-padded matrix H + iK. Replace `d.num_qubits()` with `d.h().width()`
or `d.k().width()` for the padded qubit count (`usize`). Iterate each sum's
`terms()` to read strings and weights or call `d.into_parts()` to take
ownership of `(dimension, h, k)`. The dense coefficient list, label lookup
and reconstruction API have been removed.

Replace `PauliLimits::max_coefficients` with `PauliLimits::sum.max_terms`
and set the per-coefficient bit limit in `sum.max_coefficient_bits`.
Admission budgets for two full exact sums even when the input is all zeros.
With the default 64 MiB byte limit, the maximum padded dimension is now
128. The previous default limits admitted dimension 256. Review
`max_bytes` and the work and sum limits before migrating larger inputs.

`Error` retains `From<quest_compile::language::angle::Error>` and
`From<quest_compile::language::matrix::Error>` conversions.

### `quest-cfd`

Only `CfdError` remains at the crate root. Import every domain family directly:

| Previous root or retired module | New canonical module |
| --- | --- |
| `box_geometry`, `cylinder`, `cylinder_high_order`, `simplex` | `quest_cfd::geometry::{box_geometry, cylinder, cylinder_high_order, simplex}` |
| `burgers`, `kdv`, `physical_model` | `quest_cfd::cases::{burgers, kdv, physical_model}` |
| `bdm` (`AssemblyDiagnostics`, `PeriodicBdm1`, `PressureRecovery`) | `quest_cfd::geometry::bdm` |
| `cavity_observations`, `observations` | `quest_cfd::readout::{cavity_observations, observations}` |
| `constructed_resources`, `storage`, flat `resources.rs` | `quest_cfd::resources::constructed` (`pub mod`), sizing items re-exported at `quest_cfd::resources::*` (`sizing` itself is private); `storage` is `pub(crate)` |
| Root re-exports from `configuration_space`, `histories`, `lifting`, `readout` | Import from `quest_cfd::{configuration_space, histories, lifting, readout}` directly |
| `reference_rk4` | Private `cases::reference` types are re-exported at `quest_cfd::cases::*` (via `Case::reference`); `reference_rk4` is `pub(crate)` |

## Renamed macro consumers (`__macro_support`)

Both `circuit!` and `circuit_file!` expand through a hidden `__macro_support`
module exported by **both** `quest-compile` and `quest`:

- `quest_compile::__macro_support` provides `capture_angle`, `LanguageError`,
  `Constructed`, `MacroLocation`, `Program`, `OracleFragment`,
  `load_template`, `CompileLimits`, `SemanticError`, `TypedModule`, `SourceId`,
  `SourceMap`, `SourceSnapshot`, and `SourceSpan`.
- `quest::__macro_support` re-exports `quest_compile::__macro_support`.

If a downstream package renames its dependency in `Cargo.toml`:

```toml
[dependencies]
my_compiler = { package = "quest-compile", version = "0.1" }
# or
my_quest = { package = "quest-rs", version = "0.1" }
```

keep the macro call importing `circuit!` / `circuit_file!` from that renamed
crate. The procedural macro resolves its generated helper paths through the
resolved crate root's `__macro_support` without requiring an unrenamed
`quest_compile` or `quest` dependency in scope. See
`crates/compiler/quest-compile/tests/macro_renamed.rs` and
`crates/runtime/quest/tests/macro_renamed.rs` for the standalone consumer
regression tests.

## Preserved optimizer and standalone pass calls

The entry points for bounded search and standalone passes are unchanged:

- `Optimizer::from_region(region, bindings, options)?.search(beam)` (local)
- `Optimizer::from_region(region, bindings, options)?.search_with_workers(beam, &client, seed, limits)` (`workers` feature)
- `BoundRegion::schedule_and_fuse(terminal_options, &target, &ledger)`
- `BoundRegion::fuse(...)`, `QuantumRegion::optimize_exact_with_options(...)`,
  `QuantumRegion::resynthesize_linear_candidate(...)`,
  `QuantumRegion::parity_candidate_from(...)`
- `Program<Verified>::optimize_classical(...)`,
  `Program<Verified>::optimize_quantum(...)`,
  `Program<Verified>::optimize_structured(...)`,
  `Program<Verified>::fuse_terminal(...)`
- `Program<Verified>::synthesize_rotations(...)`,
  `Program<Verified>::optimize_zx(...)`
