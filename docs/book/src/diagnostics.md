# Owned diagnostics

A diagnostic owns its machine-readable cause, human-readable message, primary
occurrence, labels, notes, suggestions, and provenance. Stable codes do not depend
on wording. Applications should branch on typed causes or codes, not parse prose.

| Code | Category |
|---|---|
| QL0001 | Syntax |
| QL0002 | Unknown symbol |
| QL0003 | Type mismatch |
| QL0004 | Arity mismatch |
| QL0005 | Resource limit |
| QL0006 | Unsupported capability |
| QL0007 | Invalid control flow / IR |
| QL0008 | Invalid source |
| QL0009 | Numerical failure |
| QL0010 | Lifecycle |
| QL0011 | Include failure |

Resource diagnostics retain the resource kind, requested quantity, and limit when
those values exist. Allocation failures and generic checked arithmetic failures use
`ResourceFailure`; they do not claim a compile-node overflow or invent requested
quantities. Stages identify parsing, admission, verification, optimization,
preparation, execution, and export boundaries.

Source snapshots retain immutable text independently of the caller's original buffer. `SourceId` identifies content custody rather than a filename. Spans use checked byte ranges and UTF-8 boundaries; a display label cannot authorize slicing a different source. Multiple labels can distinguish a failing use from a declaration. Definition, call, and include frames preserve the path to an error.

The optional `codespan-reporting` feature provides plain text rendering without terminal hooks. Optional serde support preserves the same owned data model; deserialization checks source-map identity and span invariants. The compiler does not install a global error handler or reread changed files to render an old diagnostic.

## Run failures and rejections

`Error::StructuredExecution` carries the interpreter's typed cause and an
owned diagnostic available through `Error::report()`. For an instruction
failure, the diagnostic identifies the owning program, block-local
instruction, call frames and source occurrence. A missing or mistyped input
points to its declaration when available. An unexpected input has no
declaration. These input errors reject the run before effects. Valid text
spans become labels. When an inline Rust
macro has compiler coordinates but no source snapshot, the report emits the
retained file, line, and column as a location note instead of inventing source
text. Reports survive dropping the program, prepared plan, and environment.

Both a successful `RunOutput` and an interpreter error expose
`completed_measurements` and `completed_resets`. They count successful
single-qubit operations. If the third qubit of a measurement fails, the
first two count. A successful reset counts once, even when implemented
using a measurement. Its internal measurement does not count separately.
The finite-region `Error::Execution` carries these counts, the failing
instruction index and its cause.

For a [QSVT transform or overlap](qsvt-runtime.md), `quest::qsvt::Error::Execution`
reports the failed `stage`, its `source` and `completed_stages`. A transform
checks mass as part of each projection. The initial norm belongs to
`InputProjection`, so a failure there counts zero completed stages.
On a direct transform, an invalid output mass reports `OutputProjection`
after two completed stages. An overlap checks mass during `Readout`.
The stage count remains meaningful because the stages run in fixed order.

After admission, a failed run returns neither outputs nor measurement
results. The counts say nothing about which gates ran or what state remains.
Reading or reusing the register returns `Error::IndeterminateRegister`
(lifecycle code QL0010) until [recovery](runtime.md#recovering-from-a-failed-run).

```rust
{{#include ../../../crates/compiler/quest-compile/tests/tutorials.rs:owned_diagnostic}}
```
