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

## Test distributed jobs

Follow the [job decision](adr/0042-scope-each-distributed-job-to-one-rank-group.md)
and [caller migration](distributed-job-migration.md). Use supervised
MPI jobs and check actual rank counts. Repeat the checks through public
callers when they switch. A private test or skipped launch leaves public
acceptance open.

### Lifetime and recovery

- Run real jobs on one, two and four ranks. Cover the world, equal
  groups and explicit rank-to-group mappings. Check `Ok(Some(value))`
  for participants and `Ok(None)` without driver entry for excluded ranks.
  Exercise different subgroup schedules, groups sharing a node and
  early exits. Reject reinitialisation. Require compile
  failures for escaping, cross-group and cross-thread handles.
- Exercise simultaneous registers and plans, early collective release,
  forgotten handles and cleanup after an error. Check initialisation,
  scalar diagnostics and finalisation. Fail a root report after a
  completed run. Check the dedicated error and original I/O cause at
  the root and `AnotherRank` on peers, then run another step successfully.
- In supervised children, require a logged abort without timeout for
  mismatched order, resources or teardown, callback reentry, failure
  inside an exchange or after commitment and panic on any thread.
  Retain stalled log reader and post-projection cases. A decode error
  after a completed exchange must allow rejection and successful retry.

### Preparation and replay

- Compare version 2 frozen output bytes independently for scalars,
  branching arrays, signed zero and a 16,384-axis result on a small
  stack. Test size, work and storage at the exact limit and one unit
  short, including failed writes and retry. Keep artifact bytes unchanged.
- On one rank require full admission. On two ranks build equivalent
  programs independently with different cache histories. Then change
  one nested angle, unused definition, inactive binding, zero-count
  call, sign order, phase, matrix element, sharing relation, selected
  entry, target operation, output or step count at a time. Include a
  degree-zero QSVT source. Require `CommonInputsDiffer` for unequal
  common inputs when local admission succeeds everywhere.
- Fail one input factory, binding, deployment or budget on one rank.
  Check its cause and location and `AnotherRank` for admitted peers.
  Include a register and native handles that each fit alone and fail
  together. Preserve partition refusals. After every rejection check
  reservations, prior owners, state and successful reuse.
- Run the same 2,064 complete complex basis columns per rank count
  and superpositions at one, two and four ranks. Compare with independent
  dense definitions without phase alignment. Use public initialisers
  and small common global reads in the same order. Add spectator wires
  only to extra callers needing capacity. Cover adjoints, both control
  signs, inactive sectors, controlled phase, cancellation and targets.
- Exercise matching replacement registers, width and placement mismatch
  and different run selections. Check one preparation step, one run
  step per use and exact frozen results on reuse. Vary distinct paths
  in a shared call graph separately from one, 65 and a million fixed
  repeats. A three-cycle permutation distinguishes a million from zero.
  Compare promised seeded samples on the local path. MPI measurement
  remains excluded.
- On the CFD layout, include sharded and persisted inputs too large for
  one rank's budget. Check coverage, reverse lookup, order, adjoint and
  changed replay, including faults before incompatible calls. Preserve
  one step per transform. Record logical queries, actual gates, peak
  rank and node bytes, preparation, first run, warm reuse, traffic and
  readout separately.

### Classical transport and readout

Use bounded exported classical data. Compare bounded collectives,
same-node shared memory and one-sided reads on one host and on a
multi-node HPC interconnect. Exercise local and remote peers, unequal
and empty requests, invalid offsets, overflow, capacity shortfalls and
large counts. Check every word against an independent owner, index and
generation. Preserve the [large-count case](verification/2026-10-06-large-count-mpi.md)
of `i32::MAX + 17` bytes in each direction. The
[historical probe](https://github.com/eessmann/quest-rs/issues/212#issuecomment-8182170251)
supplies a baseline only. Exclude paired blocking exchanges.

- Reserve stable storage and destinations first. For shared memory,
  verify placement, publish and synchronise visibility before readers
  start and establish completion before reuse. Include any inter-node
  leg. Never assume a device buffer can back a window.
- For one-sided reads, compare collective fence epochs with a persistent
  lock-all epoch. Include ranks with no reads. Check publication and
  readiness, completion at the closing fence or target flush, and
  completion by every reader before overwrite or collective window
  release. Local window synchronisation alone cannot establish this.
- Report fresh exports per batch separately from many reads of one
  immutable export. Measure setup, export and packing, publication,
  synchronisation, traffic, completion and teardown. Show both full
  cost and reused read latency. Record placement, MPI build, fabric,
  payloads, maximum-rank times, end-to-end results and missing runs.
  Draw cluster conclusions only from actual multi-node runs.
- Verify non-replicating readout separately through the supported
  backend operation. Check global offsets, bounded copies, empty and
  unequal chunks, unchanged state on refusal and device synchronisation
  where supported. For sparse requests copy only selected values.
  Preserve all local terms in the norm and the packed partner residual.
- Check arithmetic with order-sensitive inputs. In binary64, four
  partials `[2⁵⁴, 1, −2⁵⁴, 1]` give 0 in the constraint addition tree
  and 1 in a left fold by rank. Preserve both orders. Fold the five history
  partials, obtain the global mean before the second probability scan,
  check observable replay and keep temporal interference in the circuit.
  Compare with independent solver calculations.

## When a replacement is ready

Map the old assertions to the new property or a retained example. Replay
the former cases and demonstrate that the new check catches a known or
deliberately introduced fault. Run the affected suite and record any
change in cost. Remove only the examples whose obligations are covered.
Until step 7, account for affected OpenQASM fixtures in the
[interpreter corpus](../crates/compiler/quest-language/src/vm/reference/corpus/README.md).
Track which rules are covered and which remain open. There is no target
percentage of tests to convert.
