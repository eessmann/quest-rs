# Independent verifiers are deliberate duplication

Candidate generation and certification stay apart. A verifier re-derives its result with separate code and, where it matters, separate arithmetic, so the same bug in the producer and the checker cannot hide itself. Examples:
- exact-circuit replay and QSP/QSVT certificates;
- test-only MPFR/Rug oracles;
- the stored history's global assembly checking the streamed history's row generation, including each side's own initial state (they share one temporal layout, ADR-0011);
- symmetric vs stateless Carleman (they share only the readout layout: which coordinates are degree one and which are degree-two squares; each derives the full monomial order itself);
- matching gate execution against independently constructed small matrices, including the adjoint and signed controls.
- the QSVT circuit against the dense two-branch definition.
- a physical model's drift, which the classical reference integrates, vs the polynomial ODE that lifts consume;
- the BDM1 simplex box assembly vs the order-1 physical-space box assembly.

[ADR 0037](0037-qsvt-is-built-from-ordinary-routines.md) and [ADR 0041](0041-prepare-gate-circuits-for-the-actual-deployment.md) retire the direct matching and step-wise transform references along with custom amplitude execution. Check an encoding's selected block against its source matrix. Check a replacement for an existing operation on every complex column, including global phase. A synthesis checker must derive its result independently of the decomposition algorithm.

Consolidation must never merge a verifier into the thing it checks, and numerical tolerance never grants an exact proof. Repeated validation of the same data at several stages (for example, checking a record on load) is not an independent verifier and may share one definition. Two copies of a generator that are only tested against each other are not verification either. They should become one generator checked against a genuinely independent reference.

Originally recorded in `docs/plans/2026-09-29-architecture-synthesis.md` and `docs/plans/2026-10-08-workspace-quality.md`. The drift and box-assembly pairs were added in [Case catalogue and physical model seam for quest-cfd](https://github.com/eessmann/quest-rs/issues/9). The history pair was narrowed to assembly in [Temporal layout for stored and streamed histories](https://github.com/eessmann/quest-rs/issues/10). The Carleman pair's shared readout layout and each side's own initial state were recorded in [Lift: KvN and Carleman as two adapters](https://github.com/eessmann/quest-rs/issues/14).
