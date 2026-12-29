# Prepared sources compose under one collective step

The [distributed job](0042-scope-each-distributed-job-to-one-rank-group.md)
keeps this composition private. The allocation guarantee below applies to
sealed prepared sources. [Stored routine replay](0038-programs-run-and-are-prepared-without-expanding-routines.md#one-preparation-digest)
has a separate allowance for precharged exact arithmetic.

A prepared source offers whatever combines it (the weighted matching sum, the QSVT transform executor) two halves:
- **Local admission.** It never communicates. It returns a typed admission holding the source's execution envelope and everything its effect will need.
- **Effect-only apply.** It runs only inside a committed step's native effect, and needs that step's `Effect` token and a run token. It may perform exchanges, but opens no step of its own.

The composite calls its parts' halves inside its own single step. It folds their node peaks into its one `agree_max`, and it checks execution limits once, on the composed envelope. So one top-level apply is one collective step, however deep the composition. A source's public standalone apply is a one-step wrapper over the same two halves.

## Considered Options

- **Nested self-contained steps**, as before. Every query called the source's public apply, which re-admitted and opened its own steps inside the composite's effect. A degree-d transform over a weighted sum of K matchings opened roughly 2d(1+3K) nested steps, each with a handshake. A nested failure could also return `Err` after the register had changed ([issue #21](https://github.com/eessmann/quest-rs/issues/21)). Under ADR-0003 a nested rejection must abort anyway, so admitting again inside the effect buys nothing.
- **Each level checks its own limits on every query.** Instead, the caller sets the ceiling for the apply it invokes, and a part's own limits govern only its standalone apply.

## Consequences

- Nothing is allocated after the commit point. The typed admission precomputes what the effect needs, such as control vectors, so running out of memory cannot abort the job mid-effect.
- The source protocol is sealed. Otherwise an outside source's envelope would have to be taken on trust.
- An effect calls its parts' effect-only applies, never their public apply.

Decided in [Prepared source: one native transform executor](https://github.com/eessmann/quest-rs/issues/12).
