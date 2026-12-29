# Native QSVT stays in quest

[ADR 0041](0041-prepare-gate-circuits-for-the-actual-deployment.md) supersedes the dedicated execution paths described below. The crate boundary stands. Portable projection, projector rotation and gate descriptions belong to the compiler. QuEST preparation and execution stay in `quest`. The QSVT migration removes custom state updates and keeps distributed data preparation and loading.

[ADR 0042](0042-scope-each-distributed-job-to-one-rank-group.md) gives
the job ownership of distributed registers and prepared resources.
Keep sharded production, persisted loading and bounded gate coordination
in `quest`. Keep the pure model, persistence format, solver formulas and
CLI outside the runtime. Callers supply classical data through job stages.

## Original scope

Native QSVT stays in `quest::qsvt`, behind `quest`'s `qsvt` feature. This covers everything that runs QSVT on QuEST registers:
- the prepared sources and `PreparedSourceTransform`;
- the QSVT composites;
- the replay gate executors;
- amplitude preparation;
- the distributed matching producer;
- persisted loading and `into_prepared_matching`.

`quest-qsvt` stays the pure model and `quest-qsvt-io` stays the persistence crate. Native QSVT is bound to `quest`'s internals, not its interface:
- the native register handle, which it uses for about 30 QuEST calls;
- region execution;
- the ledger requests, which are crate-private over closed kinds (ADR-0014);
- the budget plumbing;
- `Effect`'s native register access (ADR-0006, ADR-0009);
- ten constructors written as inherent methods on `Environment` and `CollectiveEnvironment`.

Inside `quest`, all of these stay private, and the sealed seams stay sealed.

## Considered Options

- **A separate crate over `quest`, `quest-qsvt` and `quest-sys`.** `quest` would have to publish a friend surface for it:
  - native register access, which puts `Pin<&mut Qureg>` in `quest`'s interface;
  - the region execution types;
  - the ledger requests, measured entries and the stamp;
  - the budget plumbing.

  Every inherent constructor would become an extension trait, so every call site in quest-cfd and quest-qsvt-cli would change. `quest` would gain only a smaller feature matrix: the step still could not name `Canonical`. By the deletion test the boundary is a pass-through: delete it and the friend surface goes with it, with nothing reappearing in callers.
- **Splitting off only what reaches `quest` through its interface:** the distributed matching producer, which needs only the step's exchange, perhaps with persisted loading. That is a new crate for one algorithm with one outside caller. It would also split the distributed matching pipeline (produce, publish, load, prepare) and its shared reverse routing across crates.
- **Persisted loading in `quest-qsvt-io`,** behind a feature that depends on `quest`. `quest` would lose HDF5, but `quest-qsvt-io` would gain an edge to `quest`, and the producer's reverse routing would have to become public or be copied.
- **Moving the files that touch nothing in `quest` into `quest-qsvt`:** the matching cost model, and the producer's colouring and completion rounds. Each is an internal part of one native owner, so the move would make those internals public in a crate that has no caller for them.

## Consequences

- `quest` keeps its optional `quest-qsvt` and `quest-qsvt-io` dependencies, and its `qsvt` and `qsvt-io` features. `qsvt-io` implies `mpi`, because everything it gates is the MPI loader.
- Consumers keep depending on `quest` with `qsvt`, and no import path changes. No new crate needs a native capability cfg.
- Whichever CPU/MPI twins survive [CPU/MPI twins: go/no-go on one body through the single-process step](https://github.com/eessmann/quest-rs/issues/29) live in `quest::qsvt`, next to the execution context they are generic over.

Decided in [QSVT-stack crate layout: does native QSVT leave quest?](https://github.com/eessmann/quest-rs/issues/35).
