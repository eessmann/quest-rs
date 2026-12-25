# Reusable circuits are routines of three kinds

Three types hold a reusable piece of circuit today, each with its own rules. `OracleFragment` has a free adjoint but only fixed angles. `UnitaryCircuit` rewrites every gate to invert or control. An SSA `Region` marked as a gate keeps modifiers on its calls, but the exact passes give up when a call has a power. One **routine** replaces all three, and its kind says what may be done with it.

## Decision

- **Three kinds.** The kind is a Rust type on a routine's handle and a field in the program that the verifier checks.

  | Kind | Holds | Invert, control, select | Repeat | V†·V cancels |
  |---|---|---|---|---|
  | **Unitary** | exact gates and unitary routines | yes | yes | yes |
  | **Numerical** | also matrices checked as unitary within a tolerance | yes | yes | no |
  | **Effectful** | also measurement, reset, channels, other matrices, run-time control flow and work that can fail | no | yes | no |

- **No stage on a routine.** The whole program is parametric or bound. Fused code exists only in a target publication ([ADR 0026](0026-separate-portable-pass-algebra-from-target-publications.md)), which has its own program type, so `terminal_fused` goes.
- **One form for modifiers.** A call stores an adjoint flag, a repeat count and a set of signed controls. The three commute, so there is only one way to write a call. `inv @` on a numerical routine is a compile error.
- **Known counts.** Inside unitary and numerical routines every repeat and loop count is known when compiling, and nothing branches at run time. In an effectful routine, a power with a run-time count is a loop.
- **One global phase.** Each unitary or numerical routine owns one exact phase beside its body. Control turns it into a phase on the controls. In an effectful routine `gphase` stays an ordinary operation.
- **Two structures besides calls.** A **conjugation** is V, then A, then V†, where V must be a unitary routine. A **select** runs one routine when a qubit is 0 and another when it is 1.
- **Simplifying them is a pass.** Controlling only the middle of a conjugation, and dropping the qubit from a select whose routines are the same, each record a claim.
- **Same means the same entry.** Two routines are the same only if they are one entry in the program. Nothing compares matrices. A pass may merge identical routines first.

`gate` and `def` keep their names in source code. A `gate` becomes a unitary or numerical routine, and a `def` becomes an effectful one.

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
