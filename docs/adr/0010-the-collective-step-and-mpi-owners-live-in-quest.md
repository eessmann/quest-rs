# The collective step and the MPI owners live in quest

[ADR 0042](0042-scope-each-distributed-job-to-one-rank-group.md) keeps
the crate boundary and changes ownership. One scoped distributed job
owns the environment, private step machinery, MPI adapter and collective
resources for its rank group. Keep the shared step core available to CPU
code and the existing feature and native capability checks for MPI.
Only `quest-sys` performs native FFI and unsafe MPI calls.

Retire the public runtime and communicator owners, thread views, message
statuses, exchange lanes and application context with their callers.
Keep separate contexts for QuEST, agreements and bounded classical data.
The any-thread panic hook still needs `MPI_THREAD_MULTIPLE`. The
[migration plan](../distributed-job-migration.md) covers the replacements.

## Original scope

The collective step lives in `quest::collective`, together with its MPI adapter, its per-communicator sequence counters, the operation enum (ADR-0004), `Rejection` and its context seam (`ExecutionContext`, the identity adapter, `Effect`). The MPI owners move there from `quest-sys`: the runtime, the communicator, the lane and the thread view. Their teardown can then be a step, and the environment bootstrap becomes an ordinary step. The sealed `ExecutionContext` is implemented for `Environment` and `CollectiveEnvironment` and names `Register` and `CollectiveRegister`, so it can only live in `quest`. Keeping the step beside it means every crate that runs a step is `quest` or depends on it.

`quest-sys` keeps only native FFI: the cxx bridge and every `unsafe` MPI call, exported as safe functions over rsmpi handles. So `quest` depends on rsmpi directly, under its `mpi` feature, and makes only safe calls.

## Considered Options

- **A new crate between `quest-sys` and `quest`**, holding the protocol engine, the MPI adapter and the owners. The context seam would still have to stay in `quest`, so the step would be split across two crates. The new crate would not be free of QuEST either: `MpiRuntime::initialize` checks rsmpi's ABI against QuEST's MPI before `MPI_Init`, so it would still need `quest-sys`. Its only direct consumer would be `quest`.
- **The step in `quest-sys`.** Teardown and bootstrap would become steps without moving anything. But an `external-ffi-bindings` crate would hold a protocol engine and an enum that names `quest-cfd` and CLI operations, and it still could not hold the context seam.
- **`quest-sys` keeps raw MPI owners that `quest` wraps.** This gives two layers of owners, and the public inner layer has a collective `Drop` that runs no step.

## Consequences

- The step's core is always compiled. Only the MPI adapter and its owners need `all(feature = "mpi", quest_native_mpi)`. So CPU bodies that are generic over the context build without MPI, and so does `CfdError::Rejected`.
- `MpiRuntime::initialize`'s `MPI_THREAD_MULTIPLE` all-reduce is the only hand-written agreement left, because it runs before any communicator exists.
- `abort_job` is not public outside `quest`. The step and the panic hook are the only paths to a job abort, and both log first.

Decided in [Collective step: crate placement](https://github.com/eessmann/quest-rs/issues/20).
