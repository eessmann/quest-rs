# The collective step is closure-scoped

[ADR 0042](0042-scope-each-distributed-job-to-one-rank-group.md) makes
the step private. The call site below belongs to the runtime. A user
callback cannot open a nested step or choose a native effect. Reentry
aborts the job. Only the runtime can compose effects internally.

A call site opens a collective step with one closure that holds its whole local admission, and ends that closure with `commit(admitted, effect)`. The step runs every agreement, owns the epilogue, and joins the last agreement to the native effect. So an early `?` anywhere in admission becomes that rank's "no" vote, and no caller code runs between the commit point and the native effect. Only `commit` makes the token the closure must return, so admission cannot end without committing or failing. Further agreements are calls inside the closure (`agree`, `agree_max`), and a step adds a phase only when its admission needs a value from other ranks. We chose the closure because the protocol has to hold on every path out, and a library-owned epilogue is the only one a caller cannot skip.

## Considered Options

- **A type-state session** (`begin` → `agree` → `admit` → `effect`). It reads as straight-line code, but its safety lives in destructors: dropping an open session must cast a collective vote, and dropping an admitted one must abort. `mem::forget` is safe Rust and skips both, so peers stall until that rank's next step or teardown. ADR-0003 already took protocol actions out of destructors.
- **A lazy builder**, one closure per phase, run at `commit`. It leaves no caller code between phases either. But values cross phases only as tuples (eight for matching-LCU preparation). And because every closure is alive at once, admission and effect cannot share a `&mut` or an input the effect consumes (E0500 in `project`, E0505 in `prepare`).

## Consequences

- Opening a step during another step's admission can only be caught at run time, because the environment is shared (`&self`); it aborts.
- A step nested inside a native effect is still allowed.
- The step is generic over the call site's error type, `E: From<Rejection> + Display`.
- The effect does not receive a bare sequence number. `commit` hands it a branded `Effect` token instead: the token is invariant in the step's lifetime, and only `commit` creates one. The token carries the sequence number, native register access and the exchange lane. A prepared source's effect-only apply requires it (ADR-0009). This was amended in [Prepared source: one native transform executor](https://github.com/eessmann/quest-rs/issues/12).

Decided in [Collective step: interface sketch against real call sites](https://github.com/eessmann/quest-rs/issues/11). Prototype: branch `prototype/collective-step-shape`.
