# Native QSVT and postselection

Enable facade feature `qsvt`. Numerical encodings and transforms are pure Rust
owners; native registers, prepared matrices and scratch borrow an environment.
The following example runs with `cargo run -p quest-rs --example qsvt --features
qsvt --locked`. It uses a complex scalar block so losing a conjugation or global
phase changes the result.

```rust,ignore
{{#include ../../../crates/runtime/quest/examples/qsvt.rs:construct}}
```

The transform retains input/output projectors, every oracle invocation and any
bridge projection with its continuation. A projected transform cannot be used
as a coherent oracle fragment. All numerical work is binary64; construction
residuals do not grant exact inverse cancellation or theorem premises.

```rust,ignore
{{#include ../../../crates/runtime/quest/examples/qsvt.rs:execute}}
```

Execution follows input projection, main circuit, optional bridge projection
and continuation, then output projection. It preserves subnormalized vectors
and reports absolute mass at each projection. `release()` leaves that state
unchanged. `condition()` consumes the exclusive result, rejects zero success
and normalizes the retained state. Copying the mass cannot authorize a later
normalization after another operation has changed the register.

A rejection preserves every complex amplitude. For example, a width mismatch
leaves the input untouched and `ZeroSuccess` leaves the postselected state
untouched. After the commit point a failure leaves the single-process
register **indeterminate**. This includes failure during native normalization
of a positive retained mass. Transforms, prepared sources and replayed gate
streams all refuse an indeterminate register, even with an earlier replay
admission. [Reinitialize the register or explicitly accept its state](runtime.md#recovering-from-a-failed-run)
before reading it or running again.

A [stage failure](diagnostics.md#run-failures-and-rejections) reports the
stage, its cause and the number of completed stages. Under MPI a failure
after the commit point aborts the job.

An owning snapshot may escape the environment scope. Registers and prepared
resources cannot: QuEST finalization permanently retires its runtime, and an
MPI world that QuEST owns cannot be restarted. Native postselection currently
uses state vectors; coherent oracle bodies also support density execution.

```rust,ignore
{{#include ../../../crates/runtime/quest/examples/qsvt.rs:overlap}}
```

Hadamard preparation stores the reference/input superposition and three native
registers. Repeated observations reuse those registers and native matrices.
Each run restores its private working state, including after a failed observation.
Real and imaginary observations retain the complex overlap phase and an
absolute probability ledger. The native weighted-sum primitive may allocate
small internal argument vectors; the API makes no claim of zero native heap
allocations during a run.

`prepare()`, `run()` and `condition()` are one collective step each. The
admission of `prepare()` lowers the circuits, constructs the projectors, packs
the inputs and reserves the whole budget; its native effect then materializes
native storage. The Criterion `qsvt_execution` benchmark separately measures
construction, repeated execution, conditioning alone, execution plus
conditioning, and the combined construction-through-execution path. Register
initialization is benchmark setup; mathematical synthesis and certification are
separate QSP benchmarks.

The same `PreparedTransform` and `PreparedOverlap` run on a plain `Environment`
and on a `CollectiveEnvironment` over MPI; both have a `qsvt()` builder. On more
than one rank, the transform and an overlap's vectors must be equal on every
rank, and every dense operation must fit each rank's partition: idle high operand
qubits make room for it, and an overlap adds its own. A failure of either is a
rejection on every rank. `logical_snapshot()` and `physical_snapshot()` read the
whole state, so only a plain `Environment` offers them.

For distributed execution, enable both Cargo feature `mpi` and a QuEST install
configured with MPI and SUBCOMM. `CollectiveEnvironment` is absent otherwise.
Cargo resolves optional dependencies before the native capability
probe: explicitly enabling `mpi` still builds rsmpi even if a serial QuEST
package makes the public API disappear. Leave that feature disabled for a
toolchain without MPI. rsmpi supplies the caller-owned `MPI_THREAD_MULTIPLE` universe;
communicators borrow it and prepared resources borrow their collective QuEST
environment. The application documents root-only synthesis and serial IO in
[QSVT applications](qsvt-applications.md). Distributed snapshots/full-state
output and distributed solve are outside the initial supported profile.
