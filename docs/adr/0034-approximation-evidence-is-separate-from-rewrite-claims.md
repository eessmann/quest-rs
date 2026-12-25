# Approximation evidence is separate from rewrite claims

A rewrite claim says whether a program still does what it did before the rewrite. Trotter formulas, QSVT and rotation synthesis raise a different question: how far is this **routine** from the operator it was meant to be? Today one error field serves the first question, nothing answers the second, and the compiler gives no bound for a program that measures. We record **approximation evidence** separately, on the routines that approximate something, and work out a program's total from its parts.

## Decision

- **What evidence says.** It names the **intended operator** exactly, such as exp(−iHt) for an exact **Pauli sum** and time, or a rotation by an exact angle. It gives an upper bound on the operator-norm distance from it, global phase included.
- **The total is computed.** The ideal version of a program is the same program with each such routine replaced by its intended operator. The total bounds the distance between the two.

  | Structure | Bound |
  |---|---|
  | One after another | add |
  | Repeated n times | n times the bound |
  | Adjoint or control | unchanged |
  | **Select** | the larger of the two |
  | **Conjugation** V, A, V† | A's bound plus twice V's |
  | Numerical matrices alongside | multiply by the product of their norm bounds |

- **Measurement keeps the total meaningful.** In a program that measures and branches, take the largest total over any path. No set of measurement outcomes changes in probability by more than that. A loop with a run-time count makes it unknown.
- **Proven or assumed.** Only the project's own checkers create proven evidence. A bound supplied by a caller, or one that rests on a floating-point check of a matrix, is assumed. One assumed part makes the total assumed.
- **Bounds on part of the operator stay apart.** QSVT certifies only the **success sector**. That bound is reported beside the total and never added to it.
- **Rewrites.** An exact rewrite leaves evidence alone. An approximate one adds its own bound, and the intended operator stays the same. The separate local and global kinds of claim become one, because the table works out the total.
- **Rounding.** The total describes exact arithmetic. **Numerical rounding** still carries no bound, and reports say so.
- **Numbers.** Bounds are exact rationals. One that grows past its size limit is rounded up.

## Considered Options

- **Keep one error field for both questions.** An exact rewrite of a poor Trotter formula would then report no error.
- **Accept bounds that ignore global phase.** Uncontrolled, they look tighter. In tests, controlling such a routine gave a true error up to about 9,000 times the bound.
- **Add bounds without matrix norms.** A numerical matrix can have a norm slightly above one. In tests this pushed the true error to about twice the sum.
- **Add the QSVT response bound to the total.** Outside the success sector the operator can be completely wrong while that bound stays near zero.
- **Give up at the first measurement**, as today. The outcome rule above is sound and useful.

## Consequences

- A **numerical routine** names no intended operator unless a caller supplies one. On its own it adds no error, but its norm multiplies the errors around it, and its floating-point check makes the total assumed.
- A matrix whose V†V differs from the identity by at most r has norm at most √(1 + r).
- How a Trotter bound is computed, and whether it counts as proven, is decided with the Trotter formula.

Decided in [How does approximation evidence travel separately from rewrite claims?](https://github.com/eessmann/quest-rs/issues/120).
