# Prefer property tests and bounded Kani proofs

At four bits, unsigned 15 plus 1 gives zero and signed 7 plus 1 reports
overflow. These examples illustrate two rules we depend on at every
width from 1 to 64. Unsigned addition wraps at the declared width.
Signed addition rejects a sum outside the representable range.

## Decision

**Prefer property tests over lists of examples whenever a rule holds for
a family of inputs.** State the rule, the input domain and how to compute
the expected result independently. Use `proptest` for generated cases and
shrinking. Enumerate small domains when every case matters. A property
can live in a unit test or exercise a public interface.

**Prefer [Kani](https://github.com/model-checking/kani) for exhaustive
checks of small, bounded Rust operations.** Start with rules where a
single missed case can invalidate a checked value, such as a shift at the
maximum width or overflow in resource accounting. Exercise the same
production code as a caller. Keep tests of how those operations compose.

**Keep examples that specify a particular observation.** Check previous
failures, diagnostic spans, compile-fail cases and recorded trajectories
directly. Preserve required exhaustive cases and real
QuEST, FFI and multi-rank tests. A proof of Rust arithmetic says nothing
about a native call or a collective.

### Make the property fail for the right reason

- Construct valid inputs by design. Shrink the choices used to build
  them so a smaller case still exercises the rule. At a rejection
  boundary, start with a valid case, introduce one fault and check where
  it fails. Keep [checked values](0039-carry-checked-facts-to-their-consumers.md)
  intact downstream.
- Derive expected answers independently in tests and proof harnesses
  ([ADR 0002](0002-independent-verifiers-are-deliberate-duplication.md)).
  For example, compute a sum in a wider integer and apply the declared
  range without calling the implementation's overflow helper. A round
  trip alone can hide two compensating mistakes.
- Establish that the operation happened. For a rewrite, require the
  intended change before comparing results. For resource admission,
  exercise the exact limit and one unit short. Check observable state
  on failure as well as the error.
- For equivalent circuits, compare every complex amplitude, including
  global phase, without phase alignment. Check outputs and seeded samples
  exactly. State and justify numerical tolerances. Numerical agreement
  cannot certify an exact rewrite or an approximation bound.

### State what a proof covers

Put a `#[kani::proof]` harness behind `#[cfg(kani)]`. Use `kani::any()`
for symbolic inputs. Justify each assumption from the caller's contract.
When checking a constructor, include inputs it must reject. Check that
important branches are [reachable](https://model-checking.github.io/kani-verifier-blog/2023/01/30/reachability-and-sanity-checking-with-kani-cover.html)
with `kani::cover!`, including boundary values.

State the input bounds separately from the
[loop unwinding bounds](https://model-checking.github.io/kani/tutorial-loop-unwinding.html).
Keep unwinding assertions enabled. Report the harness, tool version,
target, features, command, assumptions and outcome. A timeout, a failed
unwinding assertion or an unreachable required case leaves the claim
open. A successful proof applies only to the stated domain and model.

## Considered options

- Hand-picked cases alone make gaps between examples hard to see.
- Random sampling alone can miss a single overflow or a mandatory case.
- Proving a whole simulator would pull native effects and large numerical
  state into proofs of small local rules.

## Consequences

Keep failing inputs reproducible. Report the minimized case and enough
information to replay it, including any simulator seed. Preserve a
regression when fixing the fault. Remove redundant examples once their
obligations are covered. Follow the [workspace plan](../testing-plan.md)
for migrations and the first Kani harness.
