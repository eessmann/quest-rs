# Runtime limits, effects, and ownership

The interpreter walks verified control-flow blocks, evaluates classical
instructions and sends checked requests to a `QuantumBackend`. QuEST binds
native resources to an environment. A test backend can observe the same
requests without loading QuEST.

## Before the first effect

Portable plans use checked Rust sizes. QuEST preparation checks the native
register width before reserving storage, then admits the plan against the
environment's resource and numerical limits. A valid portable plan can
therefore exceed a particular backend's capacity.

SSA verification records whether the entry region can reach a numerical
payload or a retained oracle. It follows calls and both branch edges,
including a branch that a particular input will skip. Uncalled definitions
and disconnected blocks add no requirements. The verifier still checks
every definition for recursion and frame limits.

Adapters register typed handlers through `QuantumBackend::PAYLOAD` and
`QuantumBackend::ORACLE`. Both interpreter entry points reject a missing
required handler before any quantum effect. For example, an X followed by
a conditional oracle call leaves the register untouched on an adapter
without oracle support, even when the condition is false.

`PreparedProgram::run` and `run_with_limits` first check that the register
is usable and matches the prepared owner's stamp. This includes the
environment, shape, deployment and numerical configuration. Both interpreter
entry points check every input name and type, including array shapes, even
when an input declaration follows a gate in the source. Missing, extra or
mistyped inputs and stamp mismatches are **rejections**. They leave every
amplitude unchanged. `sample_zeroed` checks the inputs once per batch before
seeding the process RNG.

A target selected by a measurement can only be checked when the instruction
runs. If it falls outside the register, the run fails and the measurement
counts as completed.

## Replaying prepared gates

`PreparedDispatch` holds static builtin requests for one verified program
and its captured values. `Interpreter::run_prepared` checks both before any
effect. A dispatch ID identifies a gate occurrence and a lane within that
publication. Clones preserve these process-local IDs. Preparing the same
snapshot again creates a fresh publication, even with identical captures.
A backend that stores requests by ID must use the matching publication.

The portable action includes the numerical adjoint. QuEST can
[share a decomposition](prepared-reuse.md) among static finite and SSA
gates. It lowers a dynamic action when its operands become available.
For example, a negative-controlled inverse Rx
uses a signed native rotation by the negated angle. Phase shifts instead
toggle the negative controls with X and restore them in reverse order.
The scalar terms in U and Sx use the same rule as an explicit global phase.
With controls, these terms change the relative phase between branches.

For example, `pow(2) @ negctrl @ rx(0.5) c, t;` with two wires in each
register issues four requests in order. The interpreter charges the four
steps before dispatching the first lane. Each backend call borrows the
prepared parameters, targets and signed controls. If the third call fails,
the register becomes indeterminate. Gate calls contribute to neither the
measurement count nor the reset count.

Runtime-dependent operands are resolved when their instruction executes.
Nested gate calls that add controls or take an adjoint use a private buffer
so that a later replay sees the original operands.

## Separate budgets

| Boundary | Representative limits |
|---|---|
| Text and includes | Source bytes, tokens, nesting, include depth/count |
| Semantic admission and SSA | Nodes, blocks, slots, qubits, owned storage |
| [Optimization](optimization.md#sizing-fusion-and-search) | Work, rounds, matrix products, peak and retained bytes, output IR limits |
| Native planning/preparation | Register, host/device, scratch and cache resources |
| Interpretation | Steps, call frames, classical storage |
| Worker process | Input/output bytes, elapsed time, bounded engine problem size |

Limits are checked quantities, not timing promises. Checked retained-size accounting includes owned strings and nested collections; a small top-level struct does not stand in for all of its heap storage. Allocation and backend failures can still occur within an admitted budget.

`InterpreterLimits` defaults to 10,000,000 steps, 64 call frames, and 64 MiB of classical storage; callers can replace these limits for a run. Native storage is capped by the environment's remaining budget, and a program without calls needs only one frame. The worker client separately defaults to 30 seconds, 512 MiB process memory, and 64 KiB output. If the platform cannot enforce its worker contract, it returns a capability error. A small iteration count in source can be a useful algorithm bound, but it does not replace interpreter step admission: an invoked body may itself contain substantial work.

## Recovering from a failed run

After run admission, **any failure** leaves the single-process register
indeterminate. This includes division by zero, a bad index, a failed
assertion, exhausted limits and native errors. Zero steps, zero call frames
or too little interpreter storage fail the run before the first gate.

On a single process, a panic in a callback such as a gate stream propagates
unchanged. If you catch it after it unwinds through an admitted run, the
register is indeterminate. A panic during admission leaves the register
unchanged. While MPI is live, any panic aborts the job.

Reads, measurements, direct gates and channels, state edits, snapshots,
copies, conversions and further runs return `Error::IndeterminateRegister`.
You can still inspect the shape and deployment. To recover, choose one of
these actions.

- Initialize a known state with `init_zero()`, `init_plus()` or
  `init_pure(&amplitudes)`. The register becomes usable only on success.
- For debugging, call `register.accept_indeterminate_state()` explicitly.
  It returns `()` and permits inspection and reuse of whatever state remains.
  Its amplitudes and normalization are unspecified.

The [diagnostic](diagnostics.md) records the cause and progress. A failed
run returns no outputs or measurement results. If a shot fails,
`sample_zeroed` returns no shots from that batch.

[Native QSVT](qsvt-runtime.md) applies the same rule to transforms, prepared
sources, replayed gates and conditioning. A zero success mass rejects
conditioning before the commit point, so the register stays readable.

## Failure order and optimization

The first classical failure in program order is reported. A compiler pass
must preserve it and must neither remove a classical failure nor add one to
a path that succeeds. An unused division can still fail. Short-circuit
operators must still skip the unselected operand.

Measurements and resets keep their order relative to classical failures.
This preserves the random draws before failure and therefore later seeded
samples in the process. Gates, matrices, channels and barriers may move past
a classical failure when their other dependencies allow it. No sequence of
completed gates is guaranteed, even without optimization. Ordering needed
only for sampling or failures does not increase circuit depth. Resource
limits and native failures may occur at different points after optimization.

MPI behavior is unchanged. The coherent program runs classical work during
preparation. A classical failure rejects the collective step before its
commit point. A native failure after the commit point aborts the job.

## Native lifetime and numerical policy

`Environment` uniquely owns a runtime whose native initialization may be entered
at most once per process. It is confined to its creating thread and implements
neither `Send` nor `Sync`. Registers and `PreparedProgram` borrow it, so their native handles are destroyed
before its scope ends. `Drop` then finalizes the runtime automatically, including
on an early `?` return or during Rust unwinding. The facade has no explicit
shutdown method.

The minimal example returns an owned snapshot from the environment's scope:

```rust,no_run
{{#include ../../../crates/runtime/quest/examples/minimal.rs}}
```

This is a process lifetime, not a restartable session. QuEST may own an MPI world;
MPI cannot be initialized again after its world is finalized. Both facade and
low-level initialization reject attempts after the environment is dropped.
Pure configuration validation before entering native initialization does not
consume the attempt. A rejected duplicate initialization leaves the existing
owner usable.

`Drop` never panics. If native finalization fails or an independently retained
low-level handle prevents safe cleanup, the bridge permanently retires QuEST.
The process continues, but subsequent native operations and initialization fail.
Native storage that cannot safely be destroyed remains allocated until process
exit. Retirement does not report successful finalization or return a recoverable
environment. Deliberately forgetting the environment, aborting, or forcibly
terminating the process can prevent RAII cleanup altogether.

Native dense/diagonal matrices and channels cached in prepared programs belong
to this runtime. Pure Rust `NumericalOperator` matrix payloads, compiled circuit
descriptions, owned faer snapshots, and owned diagnostics have independent
lifetimes and may outlive the environment.

The default environment selects CPU execution without native multithreading. GPU execution and native threading require explicit policy choices. Preparation rolls back owner reservations on failure. The caller's library can keep pure decompositions. Each run checks native numerical admission before mutation. Direct low-level bridge calls do not enter the facade's memory accounting automatically.

State vectors and density matrices have different effect semantics. Measurement and reset use trajectories for state vectors; density reset applies the complete reset channel. General channels require density registers. `PreparedProgram::sample_zeroed(shots, seeds, inputs)` seeds QuEST's process-wide RNG and initializes a zero state per shot. Each shot returns an ordinary `RunOutput`, preserving named outputs and per-qubit measurement and reset counts. The native tutorials avoid assuming a particular random measurement sequence.
