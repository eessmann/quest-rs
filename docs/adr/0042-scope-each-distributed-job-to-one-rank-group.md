# Scope each distributed job to one rank group

Two ranks can supply different valid rotation angles. Local checks and
a barrier both succeed, yet QuEST needs compatible operations in the same
order. The runtime must agree on the work, ensure it fits everywhere and
keep each rank participating even when one cannot build its input.

## Decision

Every rank in a **rank group** runs the same **driver**. The caller
allocates a register, prepares for its deployment, runs the plan and
requests results. The driver chooses the next call from shared outcomes.
Fallible local work and root I/O run inside job methods. Each closure
runs locally. The runtime exchanges only bounded classical data.

A **distributed job** in `quest` owns the group, QuEST environment and
collective resources. Its private MPI adapter manages lifetime, agreement
and bounded classical exchanges. Keep the compiler independent of MPI.
Keep native FFI, including unsafe MPI calls, in `quest-sys`.
[QuEST owns](0041-prepare-gate-circuits-for-the-actual-deployment.md#the-backend-owns-the-quantum-state)
the live state, its representation, evolution and amplitude exchange.
Never implement an operation through amplitude getters or setters.

### Open and close

- Allow one initialisation attempt per process for each of MPI and
  QuEST. Reject reinitialisation. Check the MPI ABI and
  [relayed capabilities](0018-dependents-read-a-capability-relay-through-quests-links-key-and-never-rediscover.md).
  Require `MPI_THREAD_MULTIPLE` for the any-thread panic hook.
- Select the world, equal groups or an explicit rank-to-group mapping
  before attaching QuEST. Each distributed register group needs a
  power-of-two rank count. Use `quest::Error` throughout the job API.
  The entry point returns `quest::Result<Option<T>>`. Participating ranks
  receive `Ok(Some(value))` on success. Excluded ranks skip the driver,
  participate in world shutdown and return `Ok(None)` on success.
- Discover physical placement and account for groups sharing a node.
  Isolate QuEST traffic, agreements and classical exchanges. Remove the
  application messaging context.
- Give the driver a fresh lifetime. Keep handles invariant in it, confined
  to the initialising thread and unusable in other groups. Neither results
  nor errors can borrow that lifetime. Keep communicators, message
  views, step identities, votes, effect tokens and native pointers private.
  Forbid reentry from callbacks inside a step.
- The job retains the resources even if a handle is forgotten. Offer
  early collective release. On normal return or early error, drain
  remaining owners in reverse creation order, end the QuEST environment,
  retire the group and finalise owned MPI last. Teardown participates in
  the handshake sequence. No user destructor casts a vote. Groups may
  finish at different times.

### Prepare and run

1. **Prepare in one collective step.** Borrow the register for its
   observed deployment. Build or move in a checked publication inside
   the step, keeping the gate recipe library option. Local admission
   checks eligibility, target requirements, partition and numerical
   policy, resolves bindings in order, freezes output and step counts
   and reserves resources. It returns the closed dispatch and its
   evidence without communicating. Every rank does this, even in a
   one-rank job. Coherent MPI excludes open run inputs, measurement,
   reset and noise.
2. **Agree before materialisation.** Compare [one common digest](0038-programs-run-and-are-prepared-without-expanding-routines.md#one-preparation-digest)
   and establish that the plan fits every rank and node. Charge work and
   simultaneous storage before use, including job storage, the live
   register, other owners, both publications, native pairs, pending
   uploads, device space, communication buffers and scratch. After
   commitment materialise only admitted resources and release upload
   storage. Keep the preparation sequence, group and stamp with
   `PreparedCoherentProgram`. Release the register borrow.
3. **Run in one step per use.** Compare the prepared owner and register
   sequence numbers as common inputs. Check that the register is
   determinate and matches the group, environment, shape, deployment
   and numerical fingerprint. Another matching register is valid.
   Reserve and copy the frozen result before commitment. The private
   run token permits the shared routine walk on the incoming state.
   Return the reserved result. Never reselect the plan during replay.

### Failure and reporting

Use the [private closure-scoped step](0006-the-collective-step-is-closure-scoped.md)
and its [operation enum](0004-one-compiler-checked-collective-operation-enum.md).
The runtime joins the last agreement directly to the native effect.

| Event | Outcome |
|---|---|
| Local refusal, including an early `?` during admission | Keep the cause and location on each failing rank. Admitted peers receive `AnotherRank`. |
| Successful admission everywhere with different common inputs, including run selections | All ranks receive `CommonInputsDiffer`. |
| Different handshake operations, sequences or required resources, including early teardown against another call | [Abort the MPI world](0003-divergence-and-panics-abort-the-job.md). |
| Callback reentry, panic on any thread while MPI is live, failure inside an exchange or after commitment | Log rank, operation, sequence and cause where available and abort the MPI world. Never retry a backend failure. |

Rejection releases provisional storage and preserves registers, earlier
owners and seeds. The group may continue. Root reporting has its own
step. Agree on entry, invoke the writer on the root, then agree on its
result before commitment. On failure the root receives a dedicated `quest::Error`
variant retaining the original I/O cause. Peers receive `AnotherRank`.
A rejected report may leave a partial file. It cannot undo a completed run.

### Classical data and readout

Give solvers read-only placement facts, assigned work and bounded stages
for root input, routing and ordered reductions. Keep formulas in the
domain crates. The runtime derives peers and framing, agrees on lengths
and capacities, then completes each exchange before allowing a recoverable
decode failure. Preserve the specified arithmetic order, including local
grouping and the order of combining partials.

For sharded QSVT, retain partition ownership, coverage, reverse checks and
persisted manifests. Coordinate bounded gate descriptions outside local
admission. Establish common order and direction **before** ranks can issue
incompatible gates. Check complete replays against the admitted stream.
An end-of-run digest alone comes too late. Keep
[one step per transform](0009-prepared-sources-compose-under-one-collective-step.md),
including nested sources, without gathering the matrix or storing the
expanded circuit.

**Local readout** requires a supported backend operation returning a
bounded owned copy and global offset. QuEST supplies the mapping and
device synchronisation. Empty and unequal requests still participate.
A refused read leaves the state unchanged. The QuEST extension and any
dependency change require separate review. Keep the existing CPU bridge
isolated for its current users until replacement. Repeated global range
reads still replicate each range.

Evaluate bounded collectives, same-node shared memory and one-sided
access to exported classical data. Budget the exported copies. Make
each batch visible before readers start and wait for every reader before
reusing storage. Never open a window over live backend storage.
Exclude `MPI_Sendrecv` and equivalent paired blocking loops throughout
the replacement. The single-host probe is historical evidence only.

## Considered options

A root command loop would need command serialisation, worker lifecycle
and shutdown while every rank would still need local admission. Exposing
raw MPI to drivers would leave callers responsible for failure paths and
message ordering. Independent simulations can already run as local jobs.

## Consequences

The [migration plan](../distributed-job-migration.md) identifies current
callers, removals and restoration checks. The [test plan](../testing-plan.md#test-distributed-jobs)
separates job correctness from transport measurements. This decision
changes no portable artifact.

See the [approved design](https://github.com/eessmann/quest-rs/issues/212#issuecomment-8182170251),
[approval including the collective caller](https://github.com/eessmann/quest-rs/issues/212#issuecomment-8182430829)
and [transport decision](https://github.com/eessmann/quest-rs/issues/212#issuecomment-8182439475).
