# Programs run and are prepared without expanding routines

A call to a `gate` today copies every gate of its body, with modifiers applied, before running any of them. MPI preparation goes further: it flattens the whole program into one list and charges 4,096 bytes plus 256 per qubit for each gate. A long repeated **routine**, such as a Trotter formula, would fill memory either way. We run and prepare routines as they are written.

## Decision

- **The interpreter walks the program.** At a call it goes into the routine with the call's adjoint flag, repeat count and controls. An adjoint walks the body backwards. A **conjugation** passes controls only to its middle ([ADR 0030](0030-reusable-circuits-are-routines-of-three-kinds.md)). Memory depends on how deeply calls are nested, not on how many gates run.
- **The caller checks bindings before effects.** Use the captures in the [verified program](0039-carry-checked-facts-to-their-consumers.md). Before the first quantum effect of a coherent invocation, evaluate the fallible work for each nested call path in source order. Preserve the first cause, source position, call context and completed measurements and resets. Leave unchosen effectful paths alone. An adjoint reverses quantum operations while the caller still checks in source order.
- **A fixed repeat shares its checks.** Check even a zero power where the source requires it. Check a positive fixed repeat once for its binding. During execution, recompute already checked values in bounded space from the same inputs with the same arithmetic. Recalculation must introduce no new fallible work. Changes to arguments in an effectful loop require their own checks.
- **One walk for every backend,** including programs optimised for a target. Use the gate or admitted patch circuit chosen during [preparation](0041-prepare-gate-circuits-for-the-actual-deployment.md). A routine call never dispatches to a custom amplitude kernel.
- **Prepare native resources once per routine and ordered control profile.** The signs can change what QuEST stores. Bind actual wires, angles and direction at each use. A statically zero call needs no unused native handles. Charge each request before allocation and reserve native resources through the [preparation ledger](0014-prepared-owners-walk-their-plan-once-into-ledger-requests.md).
- **Count lanes separately from executions.** Within a dispatch publication, `PreparedDispatch::gates()` lists each prepared lane once. A two-lane broadcast repeated twice reuses two IDs for four executions. A `DispatchId` alone cannot supply varying arguments. Keep IDs local to their publication.
- **MPI runs the same way.** Use `prepare_coherent` and a separate `PreparedCoherentProgram`. Keep the compact plan private and remove `try_coherent_region` and the other flattening methods. Complete fallible classical work, freeze outputs and admit resources before collective commitment.
- **Ranks compare one digest of the program,** when it is prepared. It covers every routine by content and each **streamed body** by its admitted gate digest. Ranks also agree on the deployment-specific gate plan before commitment. Later runs compare only which prepared program and register are used, as today.

### One preparation digest

The [distributed job](0042-scope-each-distributed-job-to-one-rank-group.md)
borrows the register for its actual deployment at `prepare_coherent`.
During local admission, stream one framed common input into an opaque
SHA-256 accumulator in the hidden language inspection module. Finalisation
consumes it. A match establishes agreement only. Execution requires the
checked publication, closed dispatch and admitted resources. Inspection
cannot recover a stronger handle.

- Cover the original and edited programs, ordered declarations, unused
  routines, inactive blocks, linear operands, calls, actual bindings,
  conjugations, selects, ordered control signs, adjoints, counts including
  zero and global phases. Include all immutable captures with scalar
  widths, exact angle bits and origins, signed zeros, matrix and channel bits,
  tolerances and evidence.
- Assign ordinals on first encounter across related roots. Preserve
  sharing, including the distinction between one allocation used twice
  and two equal allocations. Exclude addresses, process-local IDs,
  filenames, spare capacity and cache hits. For a retained routine include
  the selected entry, effective kind, width, arguments and modifiers
  even when a transform of degree zero makes no query.
- Include specialisations, applicable claims, selected physical operations
  in order and their contributors. Keep historical claims separate.
  Include active profiles, native matrix pair assignments in request
  order, numerical policy and common deployment decisions. Check local
  placement and capacity separately.
- Stream the version 2 frozen output iteratively. Include completed
  measurements and resets, allocated qubits, steps, output count,
  names, nested lengths and typed values. Keep the encoded size
  limit. The agreement encoding is independent of version 8 portable
  artifacts. Use the same admission walk, without a second evaluation,
  output buffer, expanded schedule or per-gate comparison.

Charge work and peak storage, including ordinal tables and traversal
scratch, before use. Release temporary tables before commitment. Closed
MPI and stored QSVT replay may use precharged, bounded Dashu temporaries
to recompute proven values. Budgeting cannot guarantee physical
allocation. Allocator failure can still abort an MPI job. The
[sealed prepared source](0009-prepared-sources-compose-under-one-collective-step.md)
retains its allocation-free effect.

### What scales with the program

Count stored definitions, call paths, prepared profiles and executed operations
separately. For example, suppose each of ten definitions calls the next twice
with different arguments. Eleven stored definitions can give 1,024 paths to
the leaf. Its routine ID alone cannot tell whether a division in its argument
will succeed. A failure on the last path must precede the outer call's first gate.

Walk paths under the existing step limit. Keep only the active frames and
admitted scratch, without collecting every path or expanded gate. Binding
work may grow with the paths visited. Increasing a positive fixed repeat
count alone adds no binding checks, plan entries or prepared lanes. Execution
still pays for the body each time. Preserve OpenQASM step accounting and
charge new Rust calls for the work executed. Preparation must account for
distinct control profiles even when the definitions are shared.

This leaves room to share more work if the implementation can establish
equivalent inputs and preserve error order, source locations and step charges.
No cache is required for correctness.

## Considered Options

- **Lower every program to a flat list for the target.** It is the simplest thing to run, but its size is the length of the run.
- **Flatten short routines and walk long ones.** There would be two ways to run a program, and one would be used less and tested less.
- **Prepare at each call.** A routine called a million times would be looked up a million times.
- **Let each rank compare only its own part.** Two ranks could then run different programs without noticing.

## Consequences

- In a throwaway model, 400 random nested programs were walked directly. All matched their definitions to 6e-15, holding at most four levels of calls. One visit per routine and control profile found exactly the native resources each run used, in all 400.
- Two gates repeated a million times need three routine visits to prepare.
- Programs that measure still cannot run under MPI. This decision does not change that.

Decided in [How do programs run and get prepared without expanding routines?](https://github.com/eessmann/quest-rs/issues/134).
See the decisions on [binding order](https://github.com/eessmann/quest-rs/issues/139#issuecomment-8113218884) and [prepared lanes](https://github.com/eessmann/quest-rs/issues/139#issuecomment-8112817772).
