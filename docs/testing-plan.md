# Moving the suite to property tests and Kani

Apply [ADR 0040](adr/0040-prefer-property-tests-and-bounded-kani-proofs.md)
one rule at a time. Start with fixed-width arithmetic. The other suites
can move independently as their code changes. The
[compiler migration](adr/0033-passes-work-on-sections-and-region-types-retire-last.md#carry-the-checks-through-the-migration)
keeps its issue order and acceptance criteria.

## 1. Turn arithmetic examples into a property

In the [classical contract](../crates/compiler/quest-language/tests/classical_contract.rs),
exercise addition at every width `w` from 1 to 64. Generate two
representable operands of the same type and width. Always include zero,
the endpoints and pairs on both sides of the overflow boundary.

- For unsigned inputs, add in `u128` and reduce modulo `1_u128 << w`.
- For signed inputs, add in `i128`. Require the exact result if it fits
  the signed range and the overflow error otherwise.
- Check the result type and width. Retain the division and divide-by-zero
  checks that share the current test.

Use the workspace `proptest` dependency. Follow the
[compiler differential tests](../crates/compiler/quest-compile/tests/differential.rs)
for running a strategy inside `#[gtest]`. Keep the generator seed separate
from any seed the program consumes.

## 2. Pilot Kani on the same boundary

1. Check the actual [width constructor and mask](../crates/compiler/quest-language/src/classical/types.rs)
   with an arbitrary `u8`. Require success exactly for `1..=64`. For each
   admitted width `w`, check that the stored width is `w` and the mask
   widened to `u128` equals `(1_u128 << w) - 1`. Cover 0, 1, 64 and 65.
   This small domain also admits a simple exhaustive test to cross-check
   the harness.
2. Extend to [signed construction](../crates/compiler/quest-language/src/classical/value.rs)
   with a symbolic `i128` and every admitted width. Check acceptance
   against the two's-complement range and raw bits against the low `w`
   bits of the input. Cover both endpoints and their immediate neighbours
   outside the range. This domain is too large to enumerate in a test.
3. Pin the Kani version for the pilot. Record how to reproduce each
   `cargo kani --harness <name>` run, its scope, result, time and peak memory
   in a [verification record](verification/README.md). Confirm a deliberate
   off-by-one fault yields a counterexample, then remove the fault and
   rerun. Report any unsupported dependencies or inconclusive checks.

The pilot is planned work. Keep normal Cargo builds and tests independent
of Kani. Use the measurements and reproducibility of the pilot to decide
which proofs to run in a separate CI job.

## 3. Migrate one family at a time

| Starting point | Property to exercise | Coverage to retain |
|---|---|---|
| [Linear SSA](../crates/compiler/quest-language/src/ssa/tests/verification/qubits.rs) | Generate valid take, operation and put sequences. Verify each original, then corrupt one binding, index or result and require rejection. | Run every existing fault category deliberately. Shrink the valid sequence while retaining the chosen fault. |
| [Exact expressions](../crates/numerics/quest-mathcore/src/exact/tests.rs) | Vary duplicate terms, signs and order. Compare normalized coefficients with independently summed small fractions. | Zero denominators, foreign symbols and exact budget boundaries. |
| [Binary64 interchange](../crates/numerics/quest-numerics/tests/arithmetic.rs) | Generate and shrink finite bit patterns. Require bitwise equality after exact import and export in each rounding direction. | Signed zeros, subnormals, halfway cases, overflow and independent rounding checks. |
| [Sparse products](../crates/numerics/quest-numerics/tests/sparse.rs) and [transforms](../crates/numerics/quest-numerics/tests/kernels.rs) | Compare small generated products and adjoints with dense arithmetic, and FFTs with a direct DFT. | Non-associative duplicate order, prime lengths and normalization conventions. |
| [Preparation ledger](../crates/runtime/quest/src/preparation/ledger/tests.rs) | Extend generated request sequences to vary sharing, rejection and release. Compare live charges with a separate accounting model. | Native resource lifetimes, subprocess isolation and real MPI runs. |
| [Matching](../crates/qsvt/quest-qsvt/tests/matching.rs) and [cell forces](../crates/solvers/quest-cfd/tests/force_recipe.rs) | Vary small sparse matrices and physical states. Compare the encoded block with the source matrix at the declared scale, and forces with the independent dense calculation. | Known sign errors and [recorded solver trajectories](../crates/solvers/quest-cfd/tests/golden_rk4.rs). |

## Test state ownership

Exercise the [backend boundary](adr/0041-prepare-gate-circuits-for-the-actual-deployment.md#the-backend-owns-the-quantum-state)
with a recording adapter. Vary the advertised capabilities without adding
a second simulator. Record each initialisation, gate, readout and seed
request. Keep independent result inspection outside the execution trace.

- **Load a state.** Generate small states with known preparation circuits.
  Include unequal amplitudes, a relative phase and permuted wires. With
  direct loading available, require the backend initialiser. Disable it
  and require a known start and actual gates. Compare both results to the
  independent input vector without phase alignment. Start one case with a
  previously used register.
- **Reject before effects.** Try an invalid input, no way to establish
  the starting state, and a circuit one unit over budget. Check that
  rejection leaves the register and next seeded sample unchanged. Inject
  a backend failure after initialisation starts and check that no fallback
  is attempted.
- **Use the operation inside a circuit.** Offer a loader and forbid its
  use during coherent preparation. Compare every basis column, the adjoint
  and both control signs. Distinguish H from H followed by X with the
  target in |1⟩ and the control in superposition.
- **Detect amplitude loops.** Fail a test on any amplitude read or write
  used to implement a gate, matching, projection or coherent preparation.
  Offer getters and setters without a projection operation or equivalent
  nonunitary route. Require rejection before effects. Preserve explicit
  input, readout and diagnostic tests.

## Test gate preparation through public interfaces

Follow [ADR 0041](adr/0041-prepare-gate-circuits-for-the-actual-deployment.md). Use CPU `prepare` and MPI
`prepare_coherent` for the same generated coherent programs. Vary the local
partition independently of rank and node memory. Force direct gates,
structured patches, general dense synthesis and rejection. Check the
exact limits and one unit short against the
[matrix admission cases](../crates/runtime/quest/tests/native_admission.rs).
Extend the Kani pilot to partition shifts, overflow and concurrent charges.

Compare full complex columns with independent matrices, including controlled
Pauli products and rotations. Check direct projection weights separately
from coherent projector rotations. Reject an insufficient synthesis bound
and a numerical change to a run promising identical samples. Check exact
outputs, seeds, reuse and rejection before effects.

Extend the [two-branch comparisons](../crates/runtime/quest/tests/qsvt_two_branch.rs)
to distributed gate generation with one, two and four ranks. Preserve
logical query counts. Record actual gates, peak bytes, preparation time
and warm timings under comparable deployments. Report measured slowdowns
even when the gate-only transition permits them.

## When a replacement is ready

Map the old assertions to the new property or a retained example. Replay
the former cases and demonstrate that the new check catches a known or
deliberately introduced fault. Run the affected suite and record any
change in cost. Remove only the examples whose obligations are covered.
Until step 7, account for affected OpenQASM fixtures in the
[interpreter corpus](../crates/compiler/quest-language/src/vm/reference/corpus/README.md).
Track which rules are covered and which remain open. There is no target
percentage of tests to convert.
