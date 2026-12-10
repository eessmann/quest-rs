# PROTOTYPE: collective step interface shape

Throwaway. Lives only on branch `prototype/collective-step-shape`, never merged.

**Question** ([Collective step: interface sketch against real call sites](https://github.com/eessmann/quest-rs/issues/11)):
what shape should the collective step's interface take at its call sites?
- How does an early return between handshake and agreement become unrepresentable?
- How do multi-phase operations read?
- How do the domain error types map onto a rejection?

The contract is already settled in [Collective step: responsibilities, adapters and abort contract](https://github.com/eessmann/quest-rs/issues/5), ADR-0003 and ADR-0004.

## Run it

```bash
cargo run  --manifest-path prototypes/collective-step-shape/Cargo.toml   # scenarios on 4 simulated ranks, Markdown out
cargo test --manifest-path prototypes/collective-step-shape/Cargo.toml --doc   # compile_fail checks
```

`RESULTS.md` is a saved copy of the scenario run.

## Layout

| file | what |
|---|---|
| `src/sim.rs` | MPI stand-in: one thread per rank, rendezvous collectives, `MPI_Abort`, stall detection |
| `src/protocol.rs` | the protocol engine every shape shares: fused fixed-size agreement frame (handshake, vote, digest, max), sticky rejection, "no" vote on early return, commit point, native effect |
| `src/scoped.rs` | shape A, closure-scoped step |
| `src/session.rs` | shape B, type-state session |
| `src/builder.rs` | shape C, lazy builder (built on A's step) |
| `src/sites/{a_scoped,b_session,c_builder}.rs` | `state_vector`, `prepare`, `prepare_matching_lcu` and `project`, rewritten once per shape |
| `src/domain.rs` | stubs with the real names, so the call sites read like the real ones |
| `src/main.rs` | scenarios P1–P4, P9, P10 from #5, plus issue #2 and a leaked session |

## The three shapes at a glance

```rust
// A: closure-scoped step
env.comm.step(Operation::StateVector, &[], |step| {
    step.require_equal(&count_bytes);
    if count.dimension() < step.ranks() { return Err(Error::Value("…")); }
    let admission = Register::admit_allocation(&env.resources, count)?;
    step.commit(admission, |admission, id| Ok(CollectiveRegister { … }))
})

// B: type-state session
let mut session = env.comm.begin(Operation::StateVector, &[]);
session.require_equal(&count_bytes);
if count.dimension() < session.ranks() { return Err(Error::Value("…")); }   // drop votes "no"
let admission = Register::admit_allocation(&env.resources, count)?;          // drop votes "no"
Ok(session.admit(admission)?.effect(|admission, id| Ok::<_, Error>(CollectiveRegister { … })))

// C: lazy builder
env.comm.step_builder(Operation::StateVector, &[])
    .admit(|ctx| -> Result<_> { …; Register::admit_allocation(&env.resources, count) })
    .commit(|admission, id| Ok(CollectiveRegister { … }))
```

## What the sketch found

**All three shapes run the same protocol, so every scenario has the same outcome in all three.** They differ in what a caller can write, and in what keeps the protocol safe when a caller writes it.

| | A scoped | B session | C builder |
|---|---|---|---|
| early `?` between agreements (issue #2) | step's epilogue votes "no" | session's `Drop` votes "no" | can only sit inside a phase closure: as A |
| `mem::forget` / leak | nothing to leak | compiles; peers stall until that rank's next step or teardown, then the job aborts | nothing to leak |
| caller code between last agreement and native effect | none: `commit` joins them | `?` there drops `Admitted`, which aborts | none |
| multi-phase reading | straight-line code inside one closure; `step.agree_max(peak)?` marks the boundary | straight-line code, no closure | one closure per phase; values cross as tuples (8 of them for matching LCU) |
| `&mut self` call sites (`project`) and moved inputs (`prepare`) | compile as written | compile as written | E0500 / E0505 until the `&mut` or owned input is threaded through admission's return |
| error-type annotations | none (the closure takes the function's error type) | `Ok::<_, Error>` in each effect | `-> Result<_>` on each phase closure |

**Agreements per operation (all shapes):**

| operation | today | sketch |
|---|---|---|
| `state_vector` | `begin` (≈ 8 collectives) + 1 agreement | 1 |
| `prepare` | ≈ 8 + 10 agreements + 2 × `equal` (≈ 8 each) ≈ 34 | 1 |
| matching-LCU preparation | ≈ 100 + 12 · ranks + 8 · compiled events | 2 |

The counts follow the prior-art research: `begin` is one `equal` of 32 bytes, each `broadcast_bytes` is two allreduces and a broadcast.

**Other findings**
- **Most of today's agreements were never needed.** Everything before the commit point in `prepare` is local, so it is one phase. Matching LCU needs a second phase only because the node check needs every rank's peak.
- **The MPI constructor becomes the CPU constructor.** Phase 1 of matching-LCU preparation is `matching_lcu.rs:243-325` nearly line for line, plus `require_equal` and a running peak. This bears on [Prepared source: one native transform executor](https://github.com/eessmann/quest-rs/issues/12).
- **Phase structure must be common.** Each frame carries the phase index and whether it is the final agreement, so a rank that takes a different number of phases aborts. A "no" vote cast by the step matches whichever agreement the peers are in.
- **`step.ranks()` is infallible**, so issue #2's actual instance (`self.size()?` between `begin` and `agree`) disappears.
- **Pre-commit exchanges fused into the agreement** (digest equality, maximum) complete on every rank or none, so a failure after them is a plain rejection. ADR-0003's "a phase that has already communicated aborts" then only applies to exchanges the caller writes by hand.
- **`MatchingLcuPreparationCommunication`**, the public count of comparison traffic, loses its meaning: the spec must delete or redefine it.

## Verdict

Decided 2026-12-10 in the resolution of [#11](https://github.com/eessmann/quest-rs/issues/11):
- **Shape: A, the closure-scoped step** ([ADR-0006](https://github.com/eessmann/quest-rs/pull/26)).
- **Phases:** `step.agree*` calls inside one admission closure end phases. A hand-written exchange goes in `step.exchange(|lane| …)`, which this sketch does not build.
- **Errors:** `E: From<Rejection> + Display`.
- **Exchanges:** only a failure *inside* an exchange aborts; ADR-0003 is narrowed accordingly.
