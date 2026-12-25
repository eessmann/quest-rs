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

Each step merges on its own, passes its tests and removes what it replaces.

| Step | What lands |
|---|---|
| 1 | The lint fix and the four correctness bugs |
| 2 | The failed-run contract ([ADR 0027](0027-a-failed-run-leaves-the-register-indeterminate.md)), and one version number for artifacts |
| 3 | Linear qubits ([ADR 0029](0029-qubits-are-linear-values-and-a-register-is-one-value.md)) |
| 4 | Routines ([ADR 0030](0030-reusable-circuits-are-routines-of-three-kinds.md)) |
| 5 | Cost summaries ([ADR 0031](0031-each-routine-has-one-cost-summary-that-composes-exactly.md)) |
| 6 | Passes move to sections and one pipeline |
| 7 | `RoutineBuilder` takes over. The region types and the old interpreter are deleted |

Other work runs alongside. Pauli strings and sums can land at any time. Pauli rotations follow step 4, and their rewrites arrive in step 6. Trotter formulas and QSVT routines follow step 5.

## Considered Options

- **Rewrite each pass directly on SSA.** The passes and the search are most of the compiler, and their tests would have to change at the same time as their algorithms.
- **Move everything in one merge.** `main` would lose its working optimiser until the last pass was done.
- **Retire the region types first.** Every pass would then have to move in the same step.
- **Keep both pipelines and share helpers.** The four duplicated passes would stay duplicated, and beam search would still not reach structured programs.

## Consequences

- Between steps 3 and 7 the finite and structured forms both exist. New operations such as Pauli rotations are added only to the new form.
- A test that builds a `QuantumRegion` changes its builder in step 7, and little else.
- After step 7, comparison with dense amplitudes is the main independent check on execution.

Decided in [How do the passes move onto one module and the region types retire?](https://github.com/eessmann/quest-rs/issues/123).
