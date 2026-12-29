# Passes work on sections, and the region types retire last

The optimiser is split between finite regions and structured programs. Exact rewriting, ZX, rotation synthesis and fusion each exist twice, and beam search reaches only finite regions. Moving to one SSA program means joining these without stopping work on `main`. We keep the algorithms, change what they are given, and delete the region types only once nothing needs them.

## Decision

- **Passes work on sections.** A **section** is a stretch of unitary work cut from one block of a **routine**. The pass rewrites it, the compiler puts it back, and the program is verified again. The change records a claim. Measuring one qubit does not end a section on the others. Sections are private to the compiler.
- **One pipeline.** Every pass joins it, including ZX and rotation synthesis. Beam search runs on sections, so it reaches programs with control flow. Candidates are compared as [ADR 0031](0031-each-routine-has-one-cost-summary-that-composes-exactly.md) says.
- **Passes go inside routines by default.** A routine is optimised once and every call to it benefits.
- **One builder.** `QuantumRegionBuilder` becomes `RoutineBuilder` with the same methods. It allocates one register, because separately declared qubits are costly to pass between blocks ([ADR 0029](0029-qubits-are-linear-values-and-a-register-is-one-value.md)).
- **Terminal outputs are whole programs.** `TargetRegion` gives way to `TargetProgram`, and `FusedRegion` to `FusedProgram`. Neither can go back into the passes ([ADR 0026](0026-separate-portable-pass-algebra-from-target-publications.md)).
- **Today's interpreter stays in the tests until the region types go.** It runs a program before promotion to linear form, and so checks independently that promotion changes nothing. It is not a production path, so [ADR 0001](0001-no-compatibility-shims.md) allows it.

### Order

Each step runs its acceptance checks and removes what it replaces.
The map keeps its blocking order even when a capability spans merges.

| Step | What lands |
|---|---|
| 1 | The lint fix and the four correctness bugs |
| 2 | The failed-run contract ([ADR 0027](0027-a-failed-run-leaves-the-register-indeterminate.md)), and one version number for artifacts |
| 3 | Linear qubits ([ADR 0029](0029-qubits-are-linear-values-and-a-register-is-one-value.md)) |
| 4 | Routines ([ADR 0030](0030-reusable-circuits-are-routines-of-three-kinds.md)) |
| 5 | Cost summaries ([ADR 0031](0031-each-routine-has-one-cost-summary-that-composes-exactly.md)) |
| 6 | Passes move to sections and one pipeline |
| 7 | `RoutineBuilder` takes over. The region types and the old interpreter are deleted |

Other work runs alongside. Pauli strings and sums can land at any time. Pauli gates and rotations follow step 4, and rotation rewrites arrive in step 6. Trotter formulas follow step 5 and Pauli rotations. After step 5,
[gate preparation](https://github.com/eessmann/quest-rs/issues/265) and
[portable projection](https://github.com/eessmann/quest-rs/issues/266)
can proceed in parallel. Both precede QSVT, which also uses the
[Pauli gates](https://github.com/eessmann/quest-rs/issues/144), the Pauli
types and the shared query schedule.

[ADR 0041](0041-prepare-gate-circuits-for-the-actual-deployment.md) assigns
live state to the backend. Step 4 can keep existing paths during the
routine migration. In #265 use the backend's initialiser when available
and otherwise admit a circuit from a known starting state. In #266
use a supported projection or its admitted equivalent. In #146 remove
custom amplitude kernels and keep coherent state preparation inside the
circuit. Preserve the logical query count and report preparation time,
warm time, executed gates
and peak storage. A measured slowdown for this transition is permitted.

### Temporary breaks

The [migration rule](https://github.com/eessmann/quest-rs/issues/108#issuecomment-8182051770)
applies throughout the map. A direct replacement may leave a capability
unavailable across issues and pull requests. Public signatures may change.
Retire obsolete callers with the path. Keep independent checks and fixtures.
Add no [compatibility layer](0001-no-compatibility-shims.md), temporary
flag, fabricated result or silent fallback.

Before removing a path, record the affected workflow, last working
revision or fixture, why direct replacement is preferable, the restoring
issue and checks to rerun. Carry this record into the pull request.
Continue acceptance runs and distinguish passes, failures and unavailable
workflows. Record missing baselines. Close each gap only after its public
replacement passes those checks. Recheck all deferred capabilities by
the end of the map, including final builder callers.

The [distributed job migration](../distributed-job-migration.md)
applies this rule to step 4 and QSVT. Preserve backend state ownership,
independent verification, every complex amplitude including global
phase, exact outputs and seeded samples throughout.

### Carry the checks through the migration

The [map](https://github.com/eessmann/quest-rs/issues/108) owns the order and
blocking links. Apply [ADR 0039](0039-carry-checked-facts-to-their-consumers.md)
and [ADR 0040](0040-prefer-property-tests-and-bounded-kani-proofs.md)
within the existing steps. At each boundary say who checks a fact, which
value carries it, and what change requires a fresh check. Prefer generated
properties for the rules below. Preserve each issue's mandatory examples,
exhaustive cases, independent verifiers and measurements.

| Work | What to demonstrate |
|---|---|
| [4 · Routines](https://github.com/eessmann/quest-rs/issues/139) | Generate small call graphs. Link one template twice with different captures. Reject a mismatched capture and stale dispatch. Compare full amplitudes, outputs, seeded samples and first failures. Measure shared paths separately from [fixed repeats](0038-programs-run-and-are-prepared-without-expanding-routines.md#what-scales-with-the-program). |
| [5 · Costs and evidence](https://github.com/eessmann/quest-rs/issues/140) | Vary nesting, signed controls and repeats. Compare counts, depth and T-depth with independent expansion. Preserve exact, upper-bound and unknown figures. Keep approximation evidence tied to its intended operator and separate from a rewrite claim. |
| [6 · Passes](https://github.com/eessmann/quest-rs/issues/141) | Generate sections that exercise an exact rewrite. Require the rewrite and compare every complex column without phase alignment. Verify the edited candidate against its captures before publishing the new snapshot. Reject stale claims and check that a failed edit leaves the admitted input available. |
| [7 · Builder](https://github.com/eessmann/quest-rs/issues/142) | Move callers and generators onto checked construction. Remove the old representations and interpreter. Compare small generated programs with independent dense calculations. |
| [Pauli strings and sums](https://github.com/eessmann/quest-rs/issues/143) | Generate short products and exact weighted sums. Compare the full matrix, including the power of i returned by multiplication, with independently constructed matrices. |
| [Pauli gates and rotations](https://github.com/eessmann/quest-rs/issues/144) | Keep the [exhaustive small cases](0032-a-pauli-rotation-is-a-core-operation-beside-the-gate-registry.md). Distinguish P from −iP under control. Check direct calls and decompositions. |
| [Trotter formulas](https://github.com/eessmann/quest-rs/issues/145) | Vary term order and angles at each formula order. Independently reconstruct the bound from the actual rotations. |
| [Gate preparation](https://github.com/eessmann/quest-rs/issues/265) | [Exercise initialisation](../testing-plan.md#test-state-ownership) with and without a loader. Force direct gates, reuse of structure, general synthesis and refusal. Check whole-program error and strict sampling. |
| [Projection](https://github.com/eessmann/quest-rs/issues/266) | Compare the unnormalised component and the coherent two-sector rotation separately with independent matrices. Reject unsupported projection even with amplitude getters and setters. |
| [QSVT](https://github.com/eessmann/quest-rs/issues/146) | Generate small encodings and both degree parities. Check coherent preparation on all basis columns with loading disabled during execution. Compare gate execution with the independent dense two-branch definition. Exercise sharded inputs on one, two and four ranks. Exercise a changed replay after admission. Keep success-sector evidence separate from whole-program bounds. |

Use the [Kani pilot](../testing-plan.md#2-pilot-kani-on-the-same-boundary)
as a model for bounded checks such as overflow when multiplying a gate
count by a repeat count. Keep the independent expansion and native tests.
The pilot adds no dependency between build issues.

## Considered Options

- **Rewrite each pass directly on SSA.** The passes and the search are most of the compiler, and their tests would have to change at the same time as their algorithms.
- **Move everything in one merge.** `main` would lose its working optimiser until the last pass was done.
- **Retire the region types first.** Every pass would then have to move in the same step.
- **Keep both pipelines and share helpers.** The four duplicated passes would stay duplicated, and beam search would still not reach structured programs.

## Consequences

- Between steps 3 and 7 the finite and structured forms both exist. New operations such as Pauli rotations are added only to the new form.
- A test that builds a `QuantumRegion` moves to the routine builder in step 7.
- After step 7, comparison with dense amplitudes is the main independent check on execution.

Decided in [How do the passes move onto one module and the region types retire?](https://github.com/eessmann/quest-rs/issues/123).
