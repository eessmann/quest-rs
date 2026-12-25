# A Trotter formula is a routine with a checked error bound

A **Trotter formula** approximates exp(−iHt) by repeating a short step of **Pauli rotations**. We build it as a **unitary routine** whose **intended operator** is that evolution. Its error bound is computed from the rotations actually built, so a mistake in the construction shows up in the bound.

## Decision

- **Inputs.** The caller gives an ordered list of terms with exact weights, a time, an order of 1, 2 or 4, and either a step count or a target error. A target error needs a known time. The order has no default.
- **Term order is part of the formula.** The caller always states it, even when starting from a **Pauli sum**, whose terms have none. Swapping rotations that do not commute makes a different formula and is never a rewrite.
- **Commuting terms are exact.** If every pair of terms commutes, the formula is one step and its evidence is zero error.
- **Angles stay exact.** Order 4 needs the irrational number u = 1/(4 − 4^(1/3)). We use a nearby fraction with a power-of-two denominator. The bound applies to the circuit built with it, so the replacement is already counted. When angles are rounded to binary64, half the sum of the rounding errors is added.
- **Steps are joined as they are built.** At orders 2 and 4 the last half-rotation of one step merges with the first of the next, exactly.
- **An identity term** becomes the routine's global phase.
- **One bound for every order.** `quest-math` computes it from the list of rotations with its own exact Pauli arithmetic. It takes the smaller of two cut-offs: the order, and the order plus two. The evidence is proven, and the [proof](../research/trotter-bound-proof.md) is written out in this repository. If the calculation does not fit its budget, the evidence is unknown.
- **Tests** compare full complex amplitudes with a dense exponential, for sign, axis and convergence at every order, and check that the bound holds on random small systems. They must fail on a reversed sign, a Y built as an X, and a wrong coefficient.

## Considered Options

- **A different published bound for each order.** One bound covers all three, so there is one proof to check and one calculation to test. At order 2 it was slightly tighter than the usual bound.
- **Compute the bound from the formula's parameters.** It would then describe the formula we meant to build. With a wrong order 4 coefficient the observed order fell to 2. The bound on the built circuit grew to match and still held.
- **Fall back to looser closed-form bounds when the budget runs out.** They ask for 15 to 35 times too many steps at order 4.
- **Pick a default order.** For an error of 1e-6 on a four-qubit Heisenberg chain, order 1 needs 12 million steps, order 2 needs 3,163 and order 4 needs 31. For loose targets or few terms the choice is less clear.
- **Take the term order from the sum's canonical order.** Over 60 orderings of one sum the error varied by a factor of two, so a silent choice would hide something that matters.

## Consequences

- Order 6 and above, and random ordering, are not offered.
- A caller may still attach a bound of their own. It is marked as assumed ([ADR 0034](0034-approximation-evidence-is-separate-from-rewrite-claims.md)).
- Large Hamiltonians whose terms all interact may exceed the budget, and will report unknown evidence.

Decided in [How is a Trotter formula built, identified and bounded?](https://github.com/eessmann/quest-rs/issues/121).
