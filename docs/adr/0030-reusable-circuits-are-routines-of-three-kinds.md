# Reusable circuits are routines of three kinds

Three types hold a reusable piece of circuit today, each with its own rules. `OracleFragment` has a free adjoint but only fixed angles. `UnitaryCircuit` rewrites every gate to invert or control. An SSA `Region` marked as a gate keeps modifiers on its calls, but the exact passes give up when a call has a power. One **routine** replaces all three, and its kind says what may be done with it.

## Decision

- **Three kinds.** Checked constructors issue `Routine<Unitary>`, `Routine<Numerical>` and `Routine<Effectful>`. A handle can give up guarantees. The low-level `ssa::Routine` is editable, so the independent verifier checks its claimed kind against its body, callees and actual captures ([ADR 0039](0039-carry-checked-facts-to-their-consumers.md)).

  | Kind | Holds | Adjoint, control, select | Exact inverse and V†·V cancellation |
  |---|---|---|---|
  | **Unitary** | exact gates and unitary routines | yes | yes |
  | **Numerical** | also matrices checked as unitary within a tolerance | yes | no |
  | **Effectful** | also measurement, reset, channels, other matrices, run-time control flow and work that can fail | no | no |

- **No stage on a routine.** The whole program is parametric or bound. Fused code exists only in a target publication ([ADR 0026](0026-separate-portable-pass-algebra-from-target-publications.md)), which has its own program type, so `terminal_fused` goes.
- **Check modifiers before simplifying.** Check each source modifier through wrappers, even under a zero power or two inverses. A numerical routine permits `adjoint @` and rejects `inv @`. Only unitary routines allow negative powers. Normalize a legal call to an adjoint flag, a checked nonnegative count and an ordered list of signed controls.
- **Known counts.** Inside unitary and numerical routines every repeat and loop count is known when compiling, and nothing branches at run time. In an effectful routine, a power with a run-time count is a loop.
- **Dynamic counts.** A numerical routine called from effectful code requires an unsigned count or a static proof that the count is nonnegative. Reject an unproven signed count at compile time. A procedure returning a value requires a positive count and returns the last result. A void procedure may run zero times. Enforce the result rule in low-level SSA and execution too.
- **One global phase.** Each unitary or numerical routine owns one exact phase beside its body. Control turns it into a phase on the controls. In an effectful routine `gphase` stays an ordinary operation.
- **Two structures besides calls.** A **conjugation** is V, then A, then V†, where V must be a unitary routine. A **select** runs one routine when a qubit is 0 and another when it is 1.
- **Simplifying them is a pass.** A rewrite to control only the middle of a conjugation records a claim. Dropping a selector also needs a claim and requires the same routine with equivalent bindings and modifiers in both arms. Calling the same entry with different angles can change the result.
- **Same means the same entry.** Two routines are the same only if they are one entry in the program. Nothing compares matrices. A pass may merge identical routines first.

`gate` and `def` keep their names in source code. A `gate` becomes a unitary or numerical routine, and a `def` becomes an effectful one. The `circuit!` routine declaration takes unitary or numerical handles. Use the structured API for effectful calls.

## Considered Options

- **Two kinds, unitary and effectful**, as the design review proposed. With a matrix that is unitary only to about 1e-6, controlling only the middle of V·A·V† was wrong by about 1e-5. Every other law held to rounding error. A single unitary kind would allow that rewrite.
- **Call it a block.** The word already means an SSA basic block, a **node block** and part of block encoding.
- **Keep the name `Region`.** `QuantumRegion` and `BoundRegion` exist until the region types retire, so one word would mean two things throughout the migration.
- **A parametric or bound stage on every routine.** It would repeat what the program's stage already says.
- **Recognise conjugations by pattern.** This needs no new structure, but control stays cheap only when a pass finds the pattern, and later rewrites can hide it.

## Consequences

- Run-time branches and loops inside `gate` bodies become compile errors. Today's compiler accepts them. No valid program in this repository was found using one.
- Arithmetic inside a `gate` body that can fail runs before the call, in the caller. A failure still stops the program before any of the routine's gates, as today.
- A generated body declares nothing. Admission works out its kind and identity ([ADR 0036](0036-a-streamed-body-is-checked-by-streaming-it-both-ways.md)).

Decided in [What is the review's block called, and what does its type guarantee?](https://github.com/eessmann/quest-rs/issues/117).
See the decisions on [signed powers](https://github.com/eessmann/quest-rs/issues/139#issuecomment-8113218884) and [procedure results](https://github.com/eessmann/quest-rs/issues/139#issuecomment-8113471322).
