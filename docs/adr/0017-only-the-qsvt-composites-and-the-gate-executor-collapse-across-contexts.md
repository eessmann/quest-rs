# Only the QSVT composites and the gate executor collapse across contexts

[ADR 0041](0041-prepare-gate-circuits-for-the-actual-deployment.md) preserves the separate CPU and coherent MPI preparation interfaces and one collective step per transform. It supersedes the assumption that all gate descriptions are locally available. Coordinate distributed inputs outside local admission. Only QuEST exchanges amplitudes for gates.

Under [ADR 0042](0042-scope-each-distributed-job-to-one-rank-group.md)
the distributed job owns the register and `PreparedCoherentProgram`.
The latter retains the closed dispatch and frozen result from
[compact preparation](0038-programs-run-and-are-prepared-without-expanding-routines.md).
The CPU interpreter retains effectful execution and run inputs. Both
use the same routine walk. Keep independent dense solver checks.

## Original scope

Two CPU/collective pairs become one body, generic over the execution context, through the single-process step (ADR-0008):
- **The QSVT composites** (`PreparedTransform`, `PreparedOverlap`, their results and `condition`). The collective forms only wrapped the CPU ones. They added a common input, a per-rank capacity check, `log2(ranks)` idle padding and one agreement, and all of these are trivial when `ranks()` is 1.
- **The replay gate executor.** The collective form opened one step per gate, but a gate stream is pure and local (ADR-0015), so per-gate equality proved nothing. The executor now offers ADR-0009's two halves: a local admission that dry-runs the stream, and an effect-only apply. A one-step `replay` wraps both halves.

Every other pair stays two adapters, because what differs between the two forms is the work itself, not only the agreement around it. A future review will see names that look like twins; this ADR records why they stay apart.

## Considered Options

- **One prepared program.** The CPU `PreparedProgram` is the structured interpreter: runtime inputs, measurement feedback, reset, Kraus channels, density matrices and seeded sampling. The collective program is lowered at preparation to a static coherent region, and its classical output is frozen once. The interpreter cannot run under MPI. A context-generic coherent program would add a second CPU `prepare` that nothing calls. The two programs already share `PreparedRegion` and the ledger (ADR-0014). The collective one is renamed `PreparedCoherentProgram` (`prepare_coherent`), so its name no longer presents it as the interpreter's twin.
- **One amplitude preparation.** The CPU path replays quest-qsvt's portable model, built from local coefficient tables, through the executor. `PreparedAmplitudes` exists because its coefficients are sharded: a distributed tree whose coefficients move between ranks by butterfly transport. A collapse would turn the CPU path into a one-part tree, and it would need the identity adapter to define `exchange`, which no other body needs. The portable model stays the reference the collective one is tested against.
- **One history solve.** `solve.rs` solves the stored history; the distributed solve streams the streamed history and builds its matching with the distributed producer. They are two pipelines over two histories, which ADR-0011 keeps as a verifier pair at assembly. A generic solve would need generic forms of amplitude preparation, the producer and the local-partition register operations. A one-rank MPI run already covers a single process.
- **One register type.** `Register` offers full-state reads, density matrices, measurement and gates; `CollectiveRegister` offers root broadcast and local-partition reads and writes. The operations both offer are one native call each. Collapsed bodies reach the native register through `Effect` instead.
- **The distributed classical kernels in quest-cfd** (force, pressure, constraints, polynomial-time fields). Their CPU forms are the dense references they are tested against. Merging them would merge a verifier into what it checks (ADR-0002).

## Consequences

- The composites and the executor are no longer behind `mpi`. Their MPI tests cover only what distribution adds: rejections when ranks disagree, runs across partitions, the dense-partition capacity limit, subgroups, and one step per call.
- The composites check capacity with the same rule as programs (`collective_admission`), not a copy of it.
- There is no identity `exchange` lane, because no collapsed body exchanges anything.

Decided in [CPU/MPI twins: go/no-go on one body through the single-process step](https://github.com/eessmann/quest-rs/issues/29).
