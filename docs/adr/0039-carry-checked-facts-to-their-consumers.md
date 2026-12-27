# Carry checked facts to their consumers

A scalar slot can have the right type and the wrong angle. A backend can
prepare resources for one matrix and receive another of the same width.
Checking a program and then accepting the captures again at execution
leaves both mistakes possible. A caller also needs to know which failures
can still occur after verification.

## Decision

When a consumer would have to reject part of its input, first ask what
value would let it proceed directly. Have the earliest boundary with enough
information produce that value. Keep its constructors private when callers
could forge the guarantee. Use an existing type, a borrowed view or a
private field when that suffices.

### What each value establishes

| Boundary | Evidence passed on | What remains open |
|---|---|---|
| Parsing, loading or editing | A candidate with source locations and explicit obligations | References, kinds, actual captures and resource limits can still be wrong. |
| Linking and independent verification | One immutable `ssa::VerifiedProgram` with the checked definitions, captures, snapshot and reachable requirements | Run inputs, call arguments, the target and available resources can vary. |
| Preparing for a target | A prepared owner holding admitted resources, dispatch information and a stamp | Each run must still establish that its environment and register match. |
| Run admission | A run token scoped to the admitted owner and register conditions | Classical failures on the chosen path, replay failures and backend errors remain possible. |

Direct interpretation can consume the verified program without native
preparation. Portable rewrites consume verified input and return candidates
for fresh verification. A target publication stays terminal
([ADR 0026](0026-separate-portable-pass-algebra-from-target-publications.md)).

### Verification binds the actual values

- Use `Program::verify(limits)` for a program without captures. Missing
  required captures are an error. `verify_with_captures` checks and retains
  the supplied scalar, exact-angle and quantum captures. Execution takes
  no second set. Run inputs remain explicit.
- A cached template stays unresolved until its imports and values are
  linked. Verify every definition, even an unused one. Derive backend
  requirements from reachable uses
  ([ADR 0019](0019-verify-reachable-requirements-and-prepare-target-recipes.md)).
  Loading bytes or trusting a kind tag cannot issue a verified snapshot.
- For [channel captures](https://github.com/eessmann/quest-rs/issues/139#issuecomment-8113747615),
  `QuantumPayload::Channel` holds an immutable `KrausChannel` checked against
  the supplied matrices, tolerance and policy. Carry that tolerance through
  finite construction, structured import and binding. On load check the
  stored matrices again at the recorded tolerance.
- Rebinding a capture or editing a program produces a candidate. Recheck
  it before publishing a fresh snapshot. Preserve the original on a failed
  speculative edit. A dispatch ID or rewrite claim from the old snapshot
  cannot authorize the new one.
- Share immutable storage where useful. Preserve exact angle representations,
  scalar bits including signed zero, and the matrix or channel contents.
  No alias may change their meaning. A reference count alone cannot enforce
  this property. Charge shared allocations by identity and reserve scratch
  and overlapping copies before allocating
  ([ADR 0022](0022-scope-optimizer-claims-and-admit-live-resources.md)).

### Keep three responsibilities separate

1. **Domain rules** describe routine kinds, linear uses, phases and legal
   transformations with data and functions that need no native environment.
   The independent verifier re-derives its facts with its own logic
   ([ADR 0002](0002-independent-verifiers-are-deliberate-duplication.md)).
2. **Backend requests** express the operations the checked program needs.
   For example, a borrowed matrix request carries ordered signed controls
   and direction. A channel has its own request. Check handler availability
   before the first effect. A request may be consumed as it is produced.
3. **Target preparation and execution** use the target's gate recipes,
   own native resources and coordinate collective steps. Bind the actual
   wires and angles at each use. Exercise CPU and MPI paths in integration
   tests.

These are responsibilities within the existing crates. One routine walk
can feed several backends without building a list of commands. Use a new
trait only where consumers genuinely need interchangeable behaviour.

## Limits of the decision

Check a fact that depends on run-time input when that input is available
on the chosen path. A checked take
can fail and its matching put cannot ([ADR 0029](0029-qubits-are-linear-values-and-a-register-is-one-value.md)).
Recheck a live register at run admission and a generated stream on replay
([ADR 0036](0036-a-streamed-body-is-checked-by-streaming-it-both-ways.md)).
Use `Result` for failures such as exhausted budgets and unsupported inputs.
Use `Option` for genuine absence. Preserve unknown bounds explicitly.
Return results and recoverable state
by value. A failed run follows [ADR 0027](0027-a-failed-run-leaves-the-register-indeterminate.md).

A valid program alone establishes neither rewrite equivalence nor accuracy
against an intended operator. Keep both kinds of evidence scoped to what
was checked ([ADR 0034](0034-approximation-evidence-is-separate-from-rewrite-claims.md)).

## Considered options

- A public `verified` flag would let a caller retain it after replacing a capture.
- Encoding every runtime fact in a Rust type would tie public signatures to
  register sizes, control profiles and deployment details. Use checked values
  for those facts. Reserve type parameters for stable distinctions such as
  the operations legal on a [routine](0030-reusable-circuits-are-routines-of-three-kinds.md).
- Rechecking all captures on every gate would duplicate work without
  establishing the independent mathematical checks the compiler needs.

## Consequences

For a parameter sweep, reuse the unresolved template and immutable payloads.
Link it once with angle θ and again with angle φ. The two snapshots may
share storage, but each runs with its own angle. In contrast, changing a
declared run input within its checked interface needs no new snapshot.
Check both cases and exercise a failed link between two successful uses.

The contract leaves the storage layout, cache policy and internal division
of verifier work open. A new public type should rule out a specific misuse
or express a capability its consumers need.

## Design sources

The [design rule](https://github.com/eessmann/quest-rs/issues/139#issuecomment-8113292859)
and [capture ownership decision](https://github.com/eessmann/quest-rs/issues/139#issuecomment-8113322694)
apply from step 4 of the [migration plan](0033-passes-work-on-sections-and-region-types-retire-last.md#order).

- [Parse, don’t validate](https://lexi-lambda.github.io/blog/2019/11/05/parse-don-t-validate/) motivates retaining the result of a check in the consumer's input.
- [Three Layer Haskell Cake](https://www.parsonsmatt.org/2018/03/22/three_layer_haskell_cake.html) motivates separating domain rules, requests and concrete effects.
- Ryan Lemmer, *Haskell Design Patterns* (2015), chapters 2, 5 and 6, discusses incremental consumers, restricted constructors and laws that still need tests.
- [QIRO](https://arxiv.org/abs/2101.11030) gives a precedent for making quantum and classical dependencies visible as SSA values.
- The [Rust documentation on shared ownership](https://doc.rust-lang.org/std/sync/struct.Arc.html) explains why interior mutation still requires a separate design decision.
