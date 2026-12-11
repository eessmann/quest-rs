# PROTOTYPE: preparation ledger and stamp interface shape

Throwaway. Lives only on branch `prototype/preparation-shape`, never merged.

**Question** ([Preparation ledger and stamp: interface sketch against real call sites](https://github.com/eessmann/quest-rs/issues/24)):
what shape should the **ledger**'s and the **stamp**'s interfaces take at their call sites?
The responsibilities are already settled in [Preparation frame: go/no-go and responsibilities](https://github.com/eessmann/quest-rs/issues/16) and ADR-0005. The run token's requirements come from [Prepared source: one native transform executor](https://github.com/eessmann/quest-rs/issues/12).

## Verdict

Decided with the user in #24: **design A**, with two additions.
- **Owner trees:** `Stamp::covers` makes part coverage part of the composite's preparation admission, so parts only `debug_assert!(accepts(&token))` at run (scenario A5).
- **Register shape:** it comes from the sealed `ExecutionContext` (`fn shape(&Self::Register<'_>) -> RegisterShape<'_>`), not from the `Shaped` trait this sketch uses.

Designs B and C stay here as the considered options.

## Run it

```bash
cargo run  --manifest-path prototypes/preparation-shape/Cargo.toml          # scenarios, Markdown out
cargo test --manifest-path prototypes/preparation-shape/Cargo.toml --doc    # compile checks (4 compile_fail, 1 compile-pass)
```

`RESULTS.md` is a saved copy of the scenario run.

## Layout

| file | what |
|---|---|
| `src/domain.rs` | stubs with the real names: `RegionPlan`, `Program`, `NumericalOperator` (`Arc`-backed), `OracleFragment`, `RuntimeResources`, `Reservation` (with `shrink_to`), `Register`, `CollectiveRegister`; native handles report QuEST's layout bytes |
| `src/step.rs` | the collective step's identity adapter: admission closure, `commit(admitted, effect)` |
| `src/a_requests.rs` | design A: requests value, closed kinds, typed ids, proof-only `RunToken`, `Measured<T>` |
| `src/b_visitor.rs` | design B: one `Walk` impl run twice through a `Ledger` seam (estimator, materializer), open kinds, closure-branded token with a payload, explicit `shrink_to` |
| `src/c_shell.rs` | design C: a `Prepared<Ops>` shell over A's internals, which walks, admits, reserves and stamps in one call |
| `src/sites/{a,b,c}.rs` | the ticket's three real preparations rewritten per design, plus the collective caller, the QSVT composite and `ReplayGateExecutor::with_resources` |

## The three designs at the `admit_plan` call site

```rust
// A: requests value. Walk once, build ops in the walk, ids out.
let mut requests = Requests::new(inputs, plan.num_qubits)?;          // fingerprint policy
let operations = plan.instructions.iter().map(|op| walk(op, &mut requests)).collect::<Result<Vec<_>>>()?;
let admitted = requests.admit()?;                                      // pure
let reservation = self.reserve(admitted.bytes())?;                     // caller reserves
let stamp = NumericalStamp::new(self, plan.num_qubits, &admitted, inputs); // density from the ledger
// materialize: `admitted.materialize()?` → Pools, addressed by the ids the ops already hold

// B: one generic walk, run twice through a ledger seam.
struct RegionWalk(RegionPlan);
impl Walk for RegionWalk { fn walk<L: Ledger>(&self, l: &mut L) -> Result<Vec<PreparedOp>> { … } }
let estimate = admit(&plan, fingerprint, available, gpu)?;   // walk #1, ops dropped
let (pools, ops) = materialize(&plan, gpu)?;                 // walk #2, after the commit point

// C: one shell call.
let admission = c_shell::admit(resources, inputs, width, |r| Ok(RegionOps { operations: …walk(op, r)…, bits }))?;
let prepared: Prepared<'env, RegionOps> = admission.materialize()?;   // pools + ops + stamp + reservation
```

## The run token at its call sites

```rust
// A and C: proof-only token, borrowing neither register nor owner.
let token = self.stamp.admit_run(register.shape(), &environment.fingerprint()?)?;   // pure
self.run_admitted(register, &token)?;                    // parts of a tree take &RunToken
let token = self.stamp.admit_environment(&environment.fingerprint()?)?;   // sample_zeroed

// B: closure-branded token carrying the zeroed bits.
let Self { stamp, operations, pools, .. } = self;         // the closure borrows the stamp for the whole run
stamp.run(Some(shape), Some(&current), || Ok(vec![false; bits]), |mut token| { … token.payload … })?
```

## What the sketch found

**Requests in, indices out**
- **A works with one walk.** Dedup gives each request its id immediately, so the walk builds the prepared ops then and there, with `MatrixId`, `ChannelId`, `ResetId` and `OracleId` in place. `materialize` only fills pools in id order. That replaces `estimate`/`estimate_native`, `include_operation`, `admit_operation_unitaries`, `prepare_operation` and `PayloadCache::{estimated_bytes, prepare}`.
- **No self-reference.** `NumericalOperator`, `Kraus` and `OracleFragment` are `Arc`-backed, so requests own cheap clones rather than borrowing the plan the admitted state also owns.
- **B walks twice** (scenario B1), and walk #2 runs after the collective commit point. Any non-native failure there, such as an `i32` conversion, becomes a job abort under MPI.
- **B's walk can't be a closure.** A closure cannot be generic over `L: Ledger`, so every owner needs a newtype and a `Walk` impl.
- **Interleaved budget check.** In A and C every request is charged against `available` as it is made, so the walk's own Rust allocations (the ops) never outrun the budget (scenario A2 rejects inside the walk, with no native call).

**Resource kinds**
- **Open kinds (B) cost type erasure.** The pools are a `TypeId → Box<dyn Any>` map, and every dispatch downcasts, which makes `Pools::get` fallible in the hot path.
- **Oracle bodies can't be a plain open kind anyway.** Their matrix variants depend on every profile the whole walk reaches, so each adapter needs a special `oracle` method and a post-walk expansion. B's sketch leaves that expansion out, which is why it materializes only 3 matrix variants where A and C materialize 6.
- **Closed kinds (A, C) keep the ids typed and the pools plain `Vec`s.** The property test can enumerate kinds.
- **The ledger answers "requires density" (A, C).** A Kraus channel was requested, so the stamp takes its register kind from `Admitted::requires_density`. B recomputes it by hand at each site (`matches!(op, Channel)`, `payloads.any(is_err)`), which is today's drift.

**Measured entries**
- **`Measured<T>` (A, C)** owns the value and its charge. `Measured::new(resources, upper, || alloc())` reserves, allocates, then shrinks to `T::retained_bytes()`. The owner stores one field, the charge drops with the value, and a growth past the bound is an error after which the environment is back where it started (A9).
- **The growth sites are separate entries.** Today there are 16 `Reservation::resize` calls, not seven.
  - Two always grow: `matching_lcu.rs:268`, by the targets vector, and `matching_lcu/collective.rs:302`, by the payload frame.
  - Three can grow, depending on their inputs: `matching_lcu/collective.rs:325`, `matching/collective.rs:173` and `persisted_matching/preparation.rs:404`.
  - The growth at `matching_lcu.rs:268` comes after `mapping` has already allocated the targets.

  Under shrink-only, each growth becomes its own measured entry, charged before its allocation (`weighted_targets`, A9).
- **B (explicit `shrink_to`)** keeps today's two fields that must stay in step.

**The run token**
- **A's proof-only `RunToken<'env>` meets all four of #12's requirements.**
  - *Unforgeable:* its fields are private and only a stamp mints it (`compile_fail`).
  - *Doesn't borrow the register or the owner:* an effect takes `&mut region`, `&mut register` and `&token` together (compile-pass doctest; the collective `run` in `sites/a.rs`).
  - *Both register types:* run admission takes a `RegisterShape` value. `Register` and `CollectiveRegister` both give one through `Shaped`; in the real code, `ExecutionContext::Register` would require `shape()`.
  - *One admission per tree:* the root mints the token and the parts take `&RunToken` (A5: one fingerprint read where today there are two).
- **Zeroed bits.** They become retained scratch charged in the ledger and cleared at the start of `run_admitted`, so the token carries nothing owner-specific and the `(Vec<bool>, Option<Vec<bool>>)` tuple goes. Today those bits are allocated per run without a budget charge.
- **The environment-only entry** (`admit_environment`) mints the same token for a register of the stamp's own shape. `sample_zeroed` checks once per batch instead of once per batch plus once per shot (A8: one fingerprint read for three shots, and nothing native on rejection).
- **Typed fingerprint presence.** `NumericalStamp::admit_run(shape, &current)` vs `Stamp::admit_run(shape)`, so a numerical owner can't skip the fingerprint. B's single `Stamp` with `Option<Fingerprint>` makes that a run-time rule.
- **B's branded closure.** It borrows the stamp for the whole run, so the body can't call a `&mut self` method; the owner has to be split by field. The collective run nests three closures: step admission, then the stamp, then the commit effect. The brand must sit inside the step's admission closure, or a rank that fails run admission never enters the step.

**Pure inputs**
- **`PreparationInputs { fingerprint, available, gpu }`** is read once by `RuntimeResources::preparation_inputs()`. The QSVT composite passes one snapshot to every part, so their frozen fingerprints agree by construction. The collective caller `require_equal`s the fingerprint and passes the same snapshot. Tests build the struct directly.
- **Run admission** takes `&Fingerprint`, read by the caller with `fingerprint()`, and only numerical stamps ask for it.

**C vs A.** C moves `reserve` and the stamp inside one call and gives every owner a `Prepared<'env, Ops>` field, which is deeper per owner. But it reverses #16's "reserve stays with the caller" and puts a shell between the owner and the stamp's own admission. For only two ledger owners (`PreparedRegion`, `PreparedProgram`), the shell's leverage is two call sites. The matching owners, which use only measured entries and a shape stamp, can't use it.
