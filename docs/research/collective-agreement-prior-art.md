# Prior art for collective agreement and abort protocols

Research for [issue #6](https://github.com/eessmann/quest-rs/issues/6), which feeds
the **collective step** deepening on the map in
[issue #4](https://github.com/eessmann/quest-rs/issues/4). Related bug:
[issue #2](https://github.com/eessmann/quest-rs/issues/2) (a local `?` between
`begin` and the agreement strands peers). Checked against `main` @ `e5d53e6` on
2026-12-09.

## Question

What do existing MPI designs do when every rank must agree on a local admission
result before an irreversible collective effect, and any failure after that point
must abort the job without stranding peers? Which of their interface ideas fit the
collective step, specifically:

1. operation identity and tag uniqueness;
2. agreement over a `Result`;
3. abort without hanging once the native effect has begun?

## Short answer

- **No MPI layer that we found encodes collective order in the type system.**
  rsmpi's types guard buffer lifetimes, not collective matching. Tools that do
  check collective matching either verify it out of band (ParTypes, a dependent
  protocol type checked by VCC), or insert a runtime handshake that compares a
  per-collective "color" before each collective and before every return,
  aborting on mismatch (PARCOACH). quest-rs's `begin` is the same idea as
  PARCOACH's handshake.
- **Agreement on a result is a bitwise-AND reduction.** ULFM's `MPIX_Comm_agree`
  ANDs an integer flag over the live processes. Its specification allows a
  non-fault-tolerant stub built on `MPI_ALLREDUCE`, which is what
  `MpiCollectiveLane::all_agree` already is. The ULFM authors recommend that
  libraries needing uniform errors "amend the existing collective operations
  with an agreement", which is the job of the collective step.
- **Revoke and shrink cannot recover from a native effect that has already
  started.** They are not in MPI 5.0. Open MPI disables them at run time unless
  asked, and they cannot repair a QuEST state that was partly mutated.
  `MPI_Abort` on `MPI_COMM_WORLD` remains the portable primitive. What prior art
  adds is to make sure it is reached on every failure path:
  - Boost.MPI aborts instead of finalizing when its environment is destroyed
    during unwinding.
  - rsmpi's maintainers suggest routing panics to `MPI_Abort`.
  - Rust's panic hook runs under both the unwinding and the aborting panic
    runtimes, but `catch_unwind` catches only unwinding panics.
- **The fix for issue #2 comes from rsmpi's scope API and from PARCOACH.**
  rsmpi's `request::scope` and `std::thread::scope` own their epilogue.
  PARCOACH treats "returning early" as an outcome that every rank must agree on.
  Together they suggest a closure-scoped step: the library runs the agreement
  after the local admission closure returns, so an early `?` or a caught panic
  becomes a `false` vote rather than a missed collective. A `Drop`-based guard
  is weaker because `mem::forget` is safe.

## Findings

### A. MPI standard baseline (MPI 5.0, June 2025)

- **A1. Collectives are matched by order, with no tag.** "Collective operations
  must be executed in the same order at all members of the communication group."
  "The starting order of collective operations on a particular communicator
  defines their matching." ([MPI 5.0 §7.14](https://www.mpi-forum.org/docs/mpi-5.0/mpi50-report/node174.htm))
- **A2. Contexts separate communication spaces.** "A context is a property of
  communicators … that allows partitioning of the communication space." Communication over distinct
  communicators does not interfere ([§8.2.2](https://www.mpi-forum.org/docs/mpi-5.0/mpi50-report/node181.htm)).
  `MPI_COMM_DUP` returns the same group with "a new context", and is
  recommended "to provide a parallel library with a duplicate communication
  space" ([§8.4.2](https://www.mpi-forum.org/docs/mpi-5.0/mpi50-report/node190.htm)).
- **A3. Error handlers.**
  - `MPI_ERRORS_ARE_FATAL` "causes the program to abort all connected MPI
    processes" and is the default initial handler for predefined communicators.
  - `MPI_ERRORS_ABORT` acts "in a manner similar to calling `MPI_ABORT` on that
    communicator".
  - "An MPI implementation may be unable or choose not to handle some failures
    that occur during MPI calls."

  ([§10.3](https://www.mpi-forum.org/docs/mpi-5.0/mpi50-report/node254.htm))
- **A4. `MPI_ABORT` is best-effort.**
  - It "makes a 'best attempt' to abort all MPI processes in the group of comm".
  - "It may not be possible for an MPI implementation to abort only the
    processes represented by comm."
  - Under the World Model, with nothing spawned or connected, it aborts every
    process of `MPI_COMM_WORLD`.

  ([§12.4.2](https://www.mpi-forum.org/docs/mpi-5.0/mpi50-report/node280.htm))
  Open MPI currently "will terminate the entire job", and "All associated
  processes are sent a SIGTERM"
  ([Open MPI `MPI_Abort`](https://docs.open-mpi.org/en/main/man-openmpi/man3/MPI_Abort.3.html)).
- **A5. MPI 5.0 has no fault-tolerance chapter.** Its change log covers
  Fortran logicals, the ABI and constant values
  ([§23.1.2](https://www.mpi-forum.org/docs/mpi-5.0/mpi50-report/node611.htm)).
  Its table of contents has no process-failure chapter
  ([report index](https://www.mpi-forum.org/docs/mpi-5.0/mpi50-report/mpi50-report.htm)).

### B. ULFM (User-Level Failure Mitigation)

- **B1. Status.**
  - **MPI Forum.** The proposal was split into slices.
    - Slice 1 covers error semantics, `MPI_COMM_REVOKE`, `GET_FAILED` and
      `ACK_FAILED`. It passed its votes (the second on 2023-02-08), is labelled
      `mpi-next`, and was closed on 2025-10-14
      ([mpi-issues#581](https://github.com/mpi-forum/mpi-issues/issues/581)).
    - Slice 2 (`MPI_COMM_AGREE`,
      [#582](https://github.com/mpi-forum/mpi-issues/issues/582)) and slice 3
      (`MPI_COMM_SHRINK`,
      [#583](https://github.com/mpi-forum/mpi-issues/issues/583)) are still
      open.
    - None of the slices appears in MPI 5.0 (A5).
  - **Open MPI.** It implements the draft proposal, calls ULFM "still an
    extension to the MPI standard", and states that "By default, fault
    tolerance is not active at run time". Enabling it takes
    `mpirun --with-ft ulfm`
    ([Open MPI ULFM](https://docs.open-mpi.org/en/main/features/ulfm.html)).
  - **MPICH.** It also exposes `MPIX_Comm_agree`, `MPIX_Comm_revoke` and
    `MPIX_Comm_shrink`
    ([MPICH `comm_api.txt`](https://github.com/pmodels/mpich/blob/0bb450dc44888a30f1a433a8d98fc88cc2fb26d8/src/binding/c/comm_api.txt)).
- **B2. Errors are local by design.** "During a collective communication, some
  processes may detect the failure, while some other may consider that the
  operation was successful; a particularity that we name non-uniform error
  reporting." Uniform reporting "would require that each communication conclude
  with a global agreement operation", which the authors call too expensive for
  every operation. Instead, "if an application is willing to pay the
  performance cost of globally consistent collective operations …, it can
  create a library which amends the existing collective operations with an
  agreement operation to decide the status of the communication."
  ([Bland et al. 2013, §4.1, §5.3, §5.5](https://icl.utk.edu/users/herault/papers/018%20-%20Post-failure%20recovery%20of%20MPI%20communication%20capability%20-%20Design%20and%20rationale%20-%20IJHPCA%20(2013).pdf);
  DOI [10.1177/1094342013488238](https://doi.org/10.1177/1094342013488238))
- **B3. `MPIX_Comm_agree`.**
  - **Semantics.** The output flag is the bitwise AND of the values contributed
    by the live processes, and the call also agrees on the set of failed
    processes. `MPIX_ERR_PROC_FAILED` is raised uniformly. The call works on
    revoked communicators and never raises `MPIX_ERR_REVOKED`
    ([Open MPI `MPIX_Comm_agree`](https://docs.open-mpi.org/en/main/man-openmpi/man3/MPIX_Comm_agree.3.html)).
  - **Intended use.** The design paper calls it "intrinsically costly" and
    "designed to be used sparingly". "Dead processes 'participate' with the
    default value 'false'" ([Bland et al. 2013, §4.5](https://icl.utk.edu/users/herault/papers/018%20-%20Post-failure%20recovery%20of%20MPI%20communication%20capability%20-%20Design%20and%20rationale%20-%20IJHPCA%20(2013).pdf)).
  - **Fallback.** Implementations without fault tolerance "can provide stubs
    that are not fault tolerant based on MPI_ALLREDUCE"
    ([mpi-issues#582](https://github.com/mpi-forum/mpi-issues/issues/582)).
  - **Algorithm.** A scalable early-returning agreement with logarithmic
    behaviour is given by Hérault et al.
    ([SC'15, DOI 10.1145/2807591.2807665](https://doi.org/10.1145/2807591.2807665);
    [ICL abstract](https://icl.utk.edu/node/889)).
- **B4. `MPIX_Comm_revoke`.**
  - **Semantics.** It is not collective: it has no matching call. It marks
    the communicator revoked at all surviving processes. Later non-local
    operations on the communicator raise `MPIX_ERR_REVOKED`, except
    agree, iagree, shrink and ishrink. There is no ordering guarantee relative
    to operations at other processes
    ([revoke](https://docs.open-mpi.org/en/main/man-openmpi/man3/MPIX_Comm_revoke.3.html),
    [is_revoked](https://docs.open-mpi.org/en/main/man-openmpi/man3/MPIX_Comm_is_revoked.3.html)).
    Open MPI describes it as: "Interrupts any communication pending on the
    communicator at all ranks"
    ([ULFM page](https://docs.open-mpi.org/en/main/features/ulfm.html)).
  - **Rationale.** Revoke lets a rank that leaves the normal flow "release
    other processes". It "has a behavior similar to `MPI_ABORT` with the
    exception that it does not abort processes". A revoked object "can never be
    repaired" ([Bland et al. 2013, §4.1, §5.4](https://icl.utk.edu/users/herault/papers/018%20-%20Post-failure%20recovery%20of%20MPI%20communication%20capability%20-%20Design%20and%20rationale%20-%20IJHPCA%20(2013).pdf)).
- **B5. `MPIX_Comm_shrink`.** A collective that builds a new communicator
  without the failed processes, "semantically equivalent to an `MPI_Comm_split`
  operation that would succeed despite failures". It never raises
  `MPIX_ERR_REVOKED` or `MPIX_ERR_PROC_FAILED`
  ([shrink](https://docs.open-mpi.org/en/main/man-openmpi/man3/MPIX_Comm_shrink.3.html)).
- **B6. A C++ binding's ULFM plugin (KaMPIng).** It sets the error handler of
  `MPI_COMM_WORLD` (not just its own communicator) to `MPI_ERRORS_RETURN`,
  because "neither MPICH nor OpenMPI currently (March 2024) support"
  per-communicator handlers for this. It maps the three ULFM error classes to
  C++ exceptions
  ([`ulfm.hpp`](https://github.com/kamping-site/kamping/blob/ae1e8617759dcf508a161f2810205ad25524d6fb/include/kamping/plugin/ulfm.hpp)).

### C. rsmpi (the `mpi` crate, 0.8.2 as locked here)

- **C1. Request scopes.** The guarded hazard is a buffer freed while MPI still
  uses it ([`request.rs` @ mpi-0.8.2](https://github.com/rsmpi/rsmpi/blob/mpi-0.8.2/src/request.rs)).
  - `Request<'a, D, S: Scope<'a>>` is `#[must_use]`. Its `Drop` panics with
    "request was dropped without being completed".
  - Every request registers with a `Scope`. `mpi::request::scope(|scope| …)`
    builds a `LocalScope<'a>` whose lifetime is made invariant with
    `PhantomData<Cell<&'a ()>>`, and buffers must outlive `'a`.
  - When a `LocalScope` is dropped with outstanding requests, it calls
    `std::process::abort()`, because "There's no way to tell MPI to release the
    buffers that were passed to it. Therefore we must abort execution."
  - `StaticScope` requires `'static` buffers instead. `WaitGuard` and
    `CancelGuard` complete requests in RAII style.
- **C2. What rsmpi's types do not cover.** Nothing in the types relates to
  collective order or matching across ranks. MPI return codes are generally
  ignored: `all_reduce_into` discards the return value of `MPI_Allreduce`
  ([`collective.rs` @ mpi-0.8.2](https://github.com/rsmpi/rsmpi/blob/mpi-0.8.2/src/collective.rs)).
  An open issue confirms that "rsmpi generally ignores any such errors"
  ([rsmpi#130](https://github.com/rsmpi/rsmpi/issues/130)).
- **C3. Agreement over a `Result`, as proposed for rsmpi.** Open issue
  [rsmpi#130](https://github.com/rsmpi/rsmpi/issues/130) gives the deadlock
  from issue #2 verbatim: `comm.barrier()?; comm.all_reduce_into(...)?;`. If the
  first call errors on one rank, the others deadlock. Proposals there:
  - **(1)** A `result.consensus(comm)?` that promotes a
    `NoncollectiveError` to a `CollectiveError<'c>` tied to the communicator's
    lifetime, so that collectives can only be called from functions that
    return collective errors.
  - **(3)** "Give up on safely propagating errors and instead get panics to
    use `MPI_Abort` and set `MPI_ERRORS_ARE_FATAL`."
  - **The ULFM pattern**, from a participant: agree on success, then
    revoke on disagreement so that ranks "charging ahead … get an error there,
    so no deadlock".
  - **Launcher default:** "most current MPI runners are simply going to kill
    everything" when a process fails.
- **C4. A panic on one rank strands peers.** In
  [rsmpi#197](https://github.com/rsmpi/rsmpi/issues/197), a `panic!` on rank 0
  leaves the other ranks hanging in `barrier`.
  - A commenter points out that unwinding still runs the `Universe` destructor,
    which calls `MPI_Finalize`
    ([`environment.rs` @ mpi-0.8.2](https://github.com/rsmpi/rsmpi/blob/mpi-0.8.2/src/environment.rs)).
    Without finalization, Open MPI tears the job down.
  - The maintainer suggested making "the panic runtime use `MPI_Abort()`", or
    `panic=abort`, and closed the issue as the application's responsibility.
  - `Communicator::abort` calls `MPI_Abort` and then `process::abort`
    ([`topology/mod.rs` @ mpi-0.8.2](https://github.com/rsmpi/rsmpi/blob/mpi-0.8.2/src/topology/mod.rs)).

### D. Rust facts that constrain a guard-based design

- `mem::forget` "is not marked as `unsafe`, because Rust's safety guarantees do
  not include a guarantee that destructors will always run"
  ([std](https://doc.rust-lang.org/std/mem/fn.forget.html)).
- `thread::scope` joins every spawned thread "before this function returns".
  Scope-owned epilogues are the standard way around the previous point
  ([std](https://doc.rust-lang.org/std/thread/fn.scope.html)).
- `catch_unwind` "only catches unwinding panics, not those that abort the
  process"
  ([std](https://doc.rust-lang.org/std/panic/fn.catch_unwind.html)). The panic
  hook "is invoked … before the panic runtime is invoked. As such, the hook
  will run with both the aborting and unwinding runtimes"
  ([std](https://doc.rust-lang.org/std/panic/fn.set_hook.html)).
- Neither `TypeId` nor `type_name` is a portable wire identity. `TypeId` hashes
  and ordering "will vary between Rust releases"
  ([std](https://doc.rust-lang.org/std/any/struct.TypeId.html)). `type_name`
  "must not be considered to be a unique identifier"
  ([std](https://doc.rust-lang.org/std/any/fn.type_name.html)).
- Typestate encodes an object's state in its type. Methods that consume `self`
  enforce transitions at compile time
  ([Embedded Rust book](https://docs.rust-embedded.org/book/static-guarantees/typestate-programming.html)).

### E. Collective protocols in types, checkers and bindings

- **E1. ParTypes**
  ([López et al., OOPSLA 2015](https://mrg.cs.ox.ac.uk/publications/protocol-based-verification-of-message-passing-parallel-programs/main.pdf),
  DOI [10.1145/2814270.2814302](https://doi.org/10.1145/2814270.2814302)).
  - Dependent protocol types for C+MPI programs, checked by the VCC verifier.
    They guarantee protocol fidelity and absence of deadlocks.
  - `broadcast i x:D.T` binds the broadcast value in the continuation.
  - A collective choice `p ? T1 : T2` is where "all processes jointly decide on
    proceeding as T1 or as T2", and "the type assignment system … makes sure
    that the value of p is common to all processes".
  - Branching is legal only on values that are already common.
- **E2. PARCOACH**
  ([Saillard, Carribault and Barthou, IJHPCA 2014](https://www.labri.fr/perso/barthou/ps/hal-01078762.pdf),
  DOI [10.1177/1094342014552204](https://doi.org/10.1177/1094342014552204)).
  - Static analysis finds the conditionals where ranks may diverge on
    collectives.
  - Instrumentation inserts `CC(comm, i_c)` before each such collective and
    `CC(comm, 0)` "before return statements". `CC` is an `MPI_Reduce` with an
    `equalsop` operator. On mismatch the root reports and calls `MPI_Abort`.
  - The paper proves that the inserted checks introduce no deadlock.
  - Its stated goal is that "all MPI processes entering the function
    eventually exit without leaving any process blocked inside a collective
    operation".
- **E3. KaMPIng (C++ MPI bindings).**
  - `is_same_on_all_ranks(value)` checks equality with one `MPI_Allreduce`
    over a `(value, equal)` pair and a custom commutative operator
    ([`is_same_on_all_ranks.hpp`](https://github.com/kamping-site/kamping/blob/ae1e8617759dcf508a161f2810205ad25524d6fb/include/kamping/comm_helper/is_same_on_all_ranks.hpp)).
  - Collectives use it in assertions that communicate and that a
    `light_communication` level can switch on or off. For example, "root()
    parameter must be the same on all ranks".
  - `bcast` checks that the root has a buffer with a collective "because
    otherwise the other ranks would already start with the broadcast and
    indefinitely wait for the root"
    ([`bcast.hpp`](https://github.com/kamping-site/kamping/blob/ae1e8617759dcf508a161f2810205ad25524d6fb/include/kamping/collectives/bcast.hpp)).
- **E4. Boost.MPI.**
  - `environment(…, bool abort_on_exception = true)`: "this object will abort
    the program if it is destructed due to an uncaught exception"
    ([`environment.hpp`](https://github.com/boostorg/mpi/blob/11304f1beae225fd8a8e77b551221061d9b1f5e9/include/boost/mpi/environment.hpp)).
  - The destructor calls `abort(-1)`, which is `MPI_Abort(MPI_COMM_WORLD, …)`,
    when `uncaught_exceptions() > 0`. It calls `MPI_Finalize` otherwise
    ([`environment.cpp`](https://github.com/boostorg/mpi/blob/737c5d4b244b5d21bc30043c310e9c9b9baaa271/src/environment.cpp)).
- **E5. Session types in Rust.** None of these targets MPI or SPMD collectives.
  - Rumpsteak: multiparty, deadlock-free, async
    ([Cutner, Yoshida and Vassor, PPoPP 2022](https://arxiv.org/abs/2112.12693)).
  - Ferrite: linear and shared sessions
    ([Chen, Balzer and Toninho, ECOOP 2022](https://drops.dagstuhl.de/entities/document/10.4230/LIPIcs.ECOOP.2022.22)).
  - Rusty Variation
    ([Kokke, ICE 2019](https://arxiv.org/abs/1909.05970)) addresses the
    affine/linear gap directly.
    - Sessions "may be dropped at any time … a process may panic", so dropping
      a session cancels it. Receiving or closing on a disconnected session
      returns an error, which "ensures that no process is left waiting for a
      message that will never come".
    - Accidental drops are flagged with `#[must_use]` and an explicit
      `cancel`.
    - The scheme relies on the transport (crossbeam channels) telling the peer
      about the drop.

## Applicability

The current protocol, for reference:

- **Handshake.** `CollectiveEnvironment::begin(tag, id, a, b)`
  (`crates/quest/src/collective.rs:204`) packs a 32-byte header and checks it
  with `equal` (`:701`). `equal` broadcasts the length, agrees, broadcasts
  8 KiB chunks and agrees again.
  - Each `broadcast` (`crates/quest-sys/src/mpi.rs:535`) runs two allreduces
    (min and max) before the `MPI_Bcast`.
  - So a single `begin` costs about 8 collective rounds.
- **Agreement.** `agree_result` (`collective.rs:690`) calls `all_agree`, an
  `MPI_MIN` allreduce of an `i32` boolean (`mpi.rs:529`). On rejection every
  rank returns one generic error, and the failing rank's own error is dropped.
- **Native effect.** `fatal` (`collective.rs:680`) wraps it in `catch_unwind`
  and calls `abort_job` on a panic or an `Err`. `abort_job` (`mpi.rs:92`)
  calls `MPI_Abort(MPI_COMM_WORLD)` and then `std::abort`
  (`crates/quest-sys/src/cxx_bindings/quest_mpi.cpp:12`).
- **Communicators.** All four duplicated communicators install
  `MPI_ERRORS_ARE_FATAL` (`mpi.rs:103`).
- **Tags.** Tags are literals spread across about a dozen files: small integers
  0–92, plus FourCC-like values such as `0x4c43_5530` and `0x4558_5442`. Tag
  92 is reused with `a` as a sub-operation. IDs come from a per-environment
  `Cell<u64>` counter.

### 1. Operation identity and tag uniqueness

- **Keep a handshake.** MPI gives no operation identity to collectives;
  matching is by order alone (A1). A mismatch is silent until it deadlocks or
  corrupts data. `begin` is the same mechanism as PARCOACH's `CC(comm, color)`
  (E2) and KaMPIng's communicating assertions (E3). quest-rs returns a uniform
  `Err` where PARCOACH aborts. That is valid because the handshake precedes any
  effect.
- **Treat "leaving" as an identity.** PARCOACH inserts `CC(comm, 0)` before
  every return. A rank that exits the step announces the exit color, so peers
  are never waiting for a collective it skipped. This is the missing half of
  issue #2. The step must emit a final contribution on every path out,
  including `?` and panics. That points to a closure-scoped step (§2, last
  bullet), not callers threading the lane by hand.
- **Make the handshake cheaper.** KaMPIng checks equality of a fixed-size value
  in a single allreduce (E3). The `begin` header is a fixed 32 bytes, so the
  roughly 8 rounds could become one. Folding the first admission vote into the
  same reduction would save another.
  - *Our observation, not from a source:* an `MPI_MIN` over `[v, !v]` per
    64-bit word detects inequality with the built-in operator. `broadcast()`
    already uses a min/max pair for the same purpose.
- **Make tag uniqueness local.** Contexts make the coordination communicator a
  private space (A2), which quest-rs already does with four `dup`s. Inside that
  space, uniqueness is by convention across about a dozen files. Options:
  - a single `enum`, or associated `const` items on step types, with one test
    asserting distinct values;
  - keep FourCC-style constants for readability.

  Do not derive wire tags from `TypeId` or `type_name` (D). Both are
  consistent within one binary, but not across builds or compiler releases.
- **Let the step own the ID counter.** Counter lockstep across ranks holds only
  because every step ends in an agreement that every rank observes. A2 and A1
  say the same about communicator order. The `identifier()` / `next_id.get()`
  split in `state_vector` (peek before, consume after) shows the hazard.

### 2. Agreement over a `Result`

- **`all_agree` is already the specified non-fault-tolerant `MPI_COMM_AGREE`
  stub** (B3). With `MPI_ERRORS_ARE_FATAL` on every lane, the ULFM
  fault-tolerant agreement adds nothing: process failures abort the job.
- **Agree on a bitmask, not a bool.** ULFM's operator is bitwise AND on an
  `int` (B3). If each rank contributes `!local_failure_classes`, one reduction
  returns the union of failure classes on every rank. For example: budget,
  invalid input, unsupported, overflow. All ranks can then return the same
  error class, and the failing rank keeps its local detail.
  - Today the failing rank's own error is discarded in favour of "collective
    preflight rejected on one or more ranks".
  - rsmpi#130 names this exact gap: "difficult to determine which error should
    actually be returned" (C3).
- **Separate local and agreed results in the types.** rsmpi#130 (C3) proposes
  `NoncollectiveError` and `CollectiveError<'c>` with a `consensus` promotion.
  ParTypes (E1) allows branching only on values that are common to all
  processes. Both say the same thing: only an *agreed* value may steer control
  flow after `begin`. For the step this could mean:
  - local admission returns a plain `Result<T, LocalError>`;
  - only the step produces an `Agreed<T>` (or a `CollectiveError`);
  - the native effect accepts only `Agreed<T>`.
- **Agree once per step.** ULFM's authors reject agreement after every
  communication as too costly. They recommend a library that adds agreement
  where uniformity is needed (B2). `prepare` currently runs about ten
  `agree_result` rounds plus two `equal` calls. Some of those rounds are
  necessary: later checks such as `equal(payload)` need every rank to have
  produced a payload. Others could merge into a single vote.
- **Use a closure-scoped step.** `mpi::request::scope` (C1) and
  `thread::scope` (D) own their epilogue, so a leaked handle cannot skip it.
  With a `Drop`-voting guard, a `mem::forget` (safe, D) or a skipped
  destructor would strand peers. A closure shape, sketched below, makes
  issue #2 unrepresentable: the closure's return value *is* the vote, and an
  early `?` inside it just votes `false`.

  ```rust
  env.step(op, |local| admit(local))?.commit(|admitted| native(admitted))
  ```

  A `catch_unwind` around the closure turns an unwinding panic during admission
  into a `false` vote as well. That keeps peers in step for unwinding panics
  only (D).

### 3. Abort without hanging once the native effect has begun

- **`MPI_Abort(MPI_COMM_WORLD)` is the right primitive.**
  - Aborting a sub-communicator is not portable: an implementation "may not"
    be able to abort only that group (A4).
  - Open MPI kills the whole job anyway (A4).
  - Boost.MPI also aborts on `MPI_COMM_WORLD` (E4).
  - `abort_job` already matches all of this, including the follow-up
    `std::abort` that rsmpi also uses (C4).
- **`MPI_ERRORS_ARE_FATAL` already covers MPI-level failures** inside the
  effect (A3). The remaining gaps are Rust-level paths that never reach
  `abort_job`:
  - **Unwinding into collective destructors.** Boost.MPI aborts instead of
    finalizing when destroyed during unwinding (E4). rsmpi#197 shows the
    failure mode when that check is missing (C4).
    - In quest-rs, a panic between steps on one rank, outside `fatal`, unwinds
      into several collective destructors: `MpiQuestEnvironment::drop` →
      `mpi_drop_quest`, then `MpiCommunicator::drop` (four
      `MPI_Comm_free`s), then `MpiRuntime::drop` → `MPI_Finalize`.
    - None of these destructors checks `std::thread::panicking()`.
    - The same applies when one rank's `?` drops the environment while its
      peers continue.
  - **`panic = "abort"` builds.** `fatal` depends on `catch_unwind`, which
    cannot see aborting panics (D). The workspace uses unwinding today. A
    process-wide panic hook that calls `MPI_Abort` would work under both
    runtimes (D). It could act always, or only while a "native effect in
    progress" flag is set. The rsmpi maintainer suggested the same (C4), and
    so does rsmpi#130's option (3) (C3).
- **Revoke and shrink do not apply after the effect begins.**
  - QuEST's own traffic on its communicator is not ULFM-aware.
  - A partly applied distributed state has no rollback.
  - ULFM is not in MPI 5.0 (A5, B1) and is off by default in Open MPI (B1).
  - Revoke's job is to release peers waiting on a rank that diverged (B4).
    In quest-rs that job is done by the cooperative vote before the effect and
    by `MPI_Abort` after it.
  - ULFM could in principle replace the vote as the remedy for issue #2 on
    runs that enable it. That is non-portable and unnecessary once the step
    owns its epilogue.
- **Cancel-on-drop does not transfer.** Rusty Variation (E5) can cancel on
  drop because its transport tells the peer. MPI collectives without ULFM have
  no such signal, so a dropped step handle cannot notify peers. It must either
  still vote (before the effect) or abort (after it).

## Open questions for the grilling session

1. **Panics during local admission.** Should they become a `false` vote, via
   `catch_unwind` in the step, or abort the job? A vote keeps the job alive but
   assumes the local state is still sound after unwinding.
2. **Unwinding into collective destructors.** Should
   `MpiRuntime`, `MpiCommunicator` and `MpiQuestEnvironment` adopt Boost.MPI's
   rule (`thread::panicking()` → `abort_job()` rather than collective cleanup)?
   And what should happen when only one rank drops a collective owner on an
   `Err` path?
3. **Panic hook.** Should `quest-sys` install a panic hook that calls
   `MPI_Abort`, always or only inside the native-effect window, so that
   `panic = "abort"` builds cannot strand peers? Who owns installing the hook:
   `MpiRuntime::initialize` or the application?
4. **Uniform error class.** Is a bitmask agreement wanted, so every rank
   returns the same error class? Or is today's generic rejection enough?
   Should the failing rank keep and return its local error?
5. **Operation identity.** Central `enum` or per-step associated `const`? Must
   ranks run identical binaries, or should identity be robust across builds
   (heterogeneous GPU/CPU nodes)? Should the handshake include a digest of the
   arguments, as `begin` packs `a` and `b`?
6. **Cost model.** May `begin` and the first vote fuse into one reduction?
   That would mean running local admission before the identity check is
   known. It is fine if admission is local and reversible, which the standing
   decision "admission precedes allocation" seems to allow. How many agreement
   rounds per step are acceptable, given `prepare`'s ten?
7. **Step shape.** Closure-scoped (the epilogue cannot be skipped) or a
   typestate guard (`Step<Begun>` → `Step<Admitted<T>>` → `commit`) whose
   `Drop` votes `false`? The guard is weaker under `mem::forget` and panics
   (D). Is that acceptable?
8. **ULFM.** Is it explicitly out of scope? The case for excluding it:
   QuEST's communicator is not ULFM-aware, ULFM is not in MPI 5.0, and it is
   opt-in at run time.

## Sources

- MPI Forum, *MPI 5.0* (2025):
  - [§7.14 Correctness](https://www.mpi-forum.org/docs/mpi-5.0/mpi50-report/node174.htm)
  - [§8.2.2 Contexts](https://www.mpi-forum.org/docs/mpi-5.0/mpi50-report/node181.htm)
  - [§8.4.2 Communicator Constructors](https://www.mpi-forum.org/docs/mpi-5.0/mpi50-report/node190.htm)
  - [§10.3 Error Handling](https://www.mpi-forum.org/docs/mpi-5.0/mpi50-report/node254.htm)
  - [§12.4.2 Aborting MPI Processes](https://www.mpi-forum.org/docs/mpi-5.0/mpi50-report/node280.htm)
  - [§23.1.2 Changes in MPI-5.0](https://www.mpi-forum.org/docs/mpi-5.0/mpi50-report/node611.htm)
  - [Contents](https://www.mpi-forum.org/docs/mpi-5.0/mpi50-report/mpi50-report.htm)
- MPI Forum issues:
  - [ULFM main issue #20](https://github.com/mpi-forum/mpi-issues/issues/20)
  - [slice 1 #581](https://github.com/mpi-forum/mpi-issues/issues/581)
  - [slice 2 #582](https://github.com/mpi-forum/mpi-issues/issues/582)
  - [slice 3 #583](https://github.com/mpi-forum/mpi-issues/issues/583)
- Open MPI:
  - [ULFM feature page](https://docs.open-mpi.org/en/main/features/ulfm.html)
  - [`MPIX_Comm_agree`](https://docs.open-mpi.org/en/main/man-openmpi/man3/MPIX_Comm_agree.3.html)
  - [`MPIX_Comm_revoke`](https://docs.open-mpi.org/en/main/man-openmpi/man3/MPIX_Comm_revoke.3.html)
  - [`MPIX_Comm_is_revoked`](https://docs.open-mpi.org/en/main/man-openmpi/man3/MPIX_Comm_is_revoked.3.html)
  - [`MPIX_Comm_shrink`](https://docs.open-mpi.org/en/main/man-openmpi/man3/MPIX_Comm_shrink.3.html)
  - [`MPI_Abort`](https://docs.open-mpi.org/en/main/man-openmpi/man3/MPI_Abort.3.html)
- MPICH: [`src/binding/c/comm_api.txt`](https://github.com/pmodels/mpich/blob/0bb450dc44888a30f1a433a8d98fc88cc2fb26d8/src/binding/c/comm_api.txt)
- W. Bland, A. Bouteiller, T. Hérault, G. Bosilca, J. Dongarra, "Post-failure
  recovery of MPI communication capability: Design and rationale", *IJHPCA*
  27(3), 2013:
  [PDF](https://icl.utk.edu/users/herault/papers/018%20-%20Post-failure%20recovery%20of%20MPI%20communication%20capability%20-%20Design%20and%20rationale%20-%20IJHPCA%20(2013).pdf),
  [DOI](https://doi.org/10.1177/1094342013488238)
- T. Hérault et al., "Practical scalable consensus for pseudo-synchronous
  distributed systems", SC'15:
  [DOI](https://doi.org/10.1145/2807591.2807665),
  [ICL](https://icl.utk.edu/node/889)
- rsmpi 0.8.2:
  - [`src/request.rs`](https://github.com/rsmpi/rsmpi/blob/mpi-0.8.2/src/request.rs)
  - [`src/collective.rs`](https://github.com/rsmpi/rsmpi/blob/mpi-0.8.2/src/collective.rs)
  - [`src/environment.rs`](https://github.com/rsmpi/rsmpi/blob/mpi-0.8.2/src/environment.rs)
  - [`src/topology/mod.rs`](https://github.com/rsmpi/rsmpi/blob/mpi-0.8.2/src/topology/mod.rs)
  - issues [#130](https://github.com/rsmpi/rsmpi/issues/130) and
    [#197](https://github.com/rsmpi/rsmpi/issues/197)
- Rust standard library:
  - [`mem::forget`](https://doc.rust-lang.org/std/mem/fn.forget.html)
  - [`thread::scope`](https://doc.rust-lang.org/std/thread/fn.scope.html)
  - [`panic::catch_unwind`](https://doc.rust-lang.org/std/panic/fn.catch_unwind.html)
  - [`panic::set_hook`](https://doc.rust-lang.org/std/panic/fn.set_hook.html)
  - [`any::TypeId`](https://doc.rust-lang.org/std/any/struct.TypeId.html)
  - [`any::type_name`](https://doc.rust-lang.org/std/any/fn.type_name.html)
- [The Embedded Rust Book, "Typestate Programming"](https://docs.rust-embedded.org/book/static-guarantees/typestate-programming.html)
- H. A. López et al., "Protocol-based verification of message-passing parallel
  programs", OOPSLA 2015:
  [PDF](https://mrg.cs.ox.ac.uk/publications/protocol-based-verification-of-message-passing-parallel-programs/main.pdf),
  [DOI](https://doi.org/10.1145/2814270.2814302)
- E. Saillard, P. Carribault, D. Barthou, "PARCOACH: Combining static and
  dynamic validation of MPI collective communications", IJHPCA 2014:
  [PDF](https://www.labri.fr/perso/barthou/ps/hal-01078762.pdf),
  [DOI](https://doi.org/10.1177/1094342014552204)
- KaMPIng:
  - [`plugin/ulfm.hpp`](https://github.com/kamping-site/kamping/blob/ae1e8617759dcf508a161f2810205ad25524d6fb/include/kamping/plugin/ulfm.hpp)
  - [`comm_helper/is_same_on_all_ranks.hpp`](https://github.com/kamping-site/kamping/blob/ae1e8617759dcf508a161f2810205ad25524d6fb/include/kamping/comm_helper/is_same_on_all_ranks.hpp)
  - [`collectives/bcast.hpp`](https://github.com/kamping-site/kamping/blob/ae1e8617759dcf508a161f2810205ad25524d6fb/include/kamping/collectives/bcast.hpp)
- Boost.MPI:
  - [`environment.hpp`](https://github.com/boostorg/mpi/blob/11304f1beae225fd8a8e77b551221061d9b1f5e9/include/boost/mpi/environment.hpp)
  - [`environment.cpp`](https://github.com/boostorg/mpi/blob/737c5d4b244b5d21bc30043c310e9c9b9baaa271/src/environment.cpp)
- Session types:
  - Z. Cutner, N. Yoshida, M. Vassor, PPoPP 2022: [arXiv 2112.12693](https://arxiv.org/abs/2112.12693)
  - R. Chen, S. Balzer, B. Toninho, ECOOP 2022: [LIPIcs](https://drops.dagstuhl.de/entities/document/10.4230/LIPIcs.ECOOP.2022.22)
  - W. Kokke, "Rusty Variation", ICE 2019: [arXiv 1909.05970](https://arxiv.org/abs/1909.05970)
