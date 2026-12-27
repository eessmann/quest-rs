# A streamed body is checked by streaming it both ways

Some **routines** are too large to store, such as the encoding of a big sparse matrix. A **streamed body** generates its gates on demand. Anyone may supply one, because admission works out every fact the compiler uses by streaming the gates once forwards and once backwards.

Today a source declares its own identity, and nothing compares its two directions. In a throwaway test, an encoding whose backward stream dropped one gate was accepted. Running a QSVT transform over it and then the adjoint was off by 0.94.

## Decision

- **Open to anyone.** A source gives its number of qubits and its gates in both directions, and declares nothing else. The source supplies gate descriptions only.
- **One operation type.** The stream lends the program's own operations, without allocating for each gate. This replaces `ReplayGate` and `ReplayKind`. Only unitary gates with fixed angles are allowed: no matrices, calls or measurements. So the routine is always a **unitary routine**.
- **What admission checks.** Every gate must be valid for the qubits given. The backward stream must be the forward one with each gate inverted and the order reversed. Both are compared by a fingerprint that needs no stored gates. Work has a limit, and a source over it is refused.
- **What admission works out.** The digest and the exact **cost summary**.
- **What admission cannot know.** Whether the circuit encodes the matrix its author meant. That claim is **approximation evidence**, and is assumed unless one of our own checkers proves it ([ADR 0034](0034-approximation-evidence-is-separate-from-rewrite-claims.md)).
- **Later replays are checked.** Every complete replay recomputes the fingerprint and must match the admitted one. If it does not match during a run, the run has failed ([ADR 0027](0027-a-failed-run-leaves-the-register-indeterminate.md)).
- **The digest** is a SHA-256 of the number of qubits and the forward gates. Two recipes that emit the same gates agree, and a pass may merge them into one entry.
- **Passes treat it as closed.** They may invert, control, repeat, cancel, move and price calls to it. A pass may expand it into stored gates only under a size limit. Saving a program needs that expansion first.
- **Running it.** The executor prepares supported gates under [ADR 0041](0041-prepare-gate-circuits-for-the-actual-deployment.md). Preserve the checked stream, its direction and ordered controls.
- **Distributed sources.** Ranks may coordinate a bounded stream of gate descriptions from sharded data. Agree on the same sequence without gathering the matrix. A record digest alone cannot authorise execution. Only QuEST moves amplitudes during gates.

## Considered Options

- **Accept a declared cost or digest, with a weaker label.** Checking 64,000 gates on 16 qubits took 0.12 s, most of it on the depth tables. The largest CFD encoding on record has 43,000 gates. There is no need to trust a declaration.
- **Ask for the forward direction only, and reverse it ourselves.** That needs the whole stream in memory, which is what a streamed body avoids.
- **Allow commuting gates in a different order when running backwards.** It would accept a few more correct sources, but the check would need to know which gates commute. All ten encodings tested already reverse exactly.
- **Build the digest from the recipe,** as today. Two recipes for the same gates then differ, and a wrong recipe can still carry a matching identity.
- **Seal the interface.** Tests and outside crates already supply their own encodings, and admission removes the reason to stop them.

## Consequences

- Today's whole QSVT transform would be refused: it reverses correctly but emits some commuting phases in another order. It becomes stored structure instead of a stream.
- A cost is never declared, and neither is a kind. This narrows [ADR 0030](0030-reusable-circuits-are-routines-of-three-kinds.md) and [ADR 0031](0031-each-routine-has-one-cost-summary-that-composes-exactly.md), which allowed a generated body to declare them.
- The fingerprint catches mistakes and is not a defence against a hostile source.

Decided in [Who may supply a streamed body, and what does admission check?](https://github.com/eessmann/quest-rs/issues/118).
