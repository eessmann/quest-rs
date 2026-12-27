# Each routine has one cost summary that composes exactly

Costs are counted in several ways today: `CliffordCost`, the portable score, the **logical estimate**, the **target forecast**, and a gate counter in `quest-cfd`. Most walk an expanded circuit, and none can price a repeated **routine** without visiting every gate. We give each routine one **cost summary**, built from the summaries of the routines it calls. A throwaway model of these rules matched full expansion on 8,000 random nested routines, in every count, depth and T-depth.

## Decision

- **One summary feeds every score.** It holds gate counts, the set of distinct matrices, and two **path tables**, one for depth and one for T-depth.
- **What a count is keyed by:** the operation, how many controls are positive, how many are negative, and whether it takes an outer control. The signs matter because QuEST does extra work for some gates under a negative control. The last mark is needed because the outer parts of a **conjugation** ignore a control on the whole. A matrix entry also keeps the order of its control signs, which can affect what QuEST stores.
- **Counts add, matrices do not.** A repeat multiplies counts and leaves the set of matrices alone. A count too large to hold is an error and is never clamped.
- **Depth is exact.** A path table gives the longest path from each qubit on entry to each qubit on exit. Tables combine in sequence, a repeat is a power, and an adjoint swaps entry and exit. A second pair of tables describes the routine under an outer control.
- **Labels.** Every figure is exact, an upper bound or unknown, and a total takes the weakest label of its parts. A loop with a run-time count is unknown. A run-time branch is an upper bound, taking the larger arm for each figure. A **streamed body** is counted exactly when it is admitted ([ADR 0036](0036-a-streamed-body-is-checked-by-streaming-it-both-ways.md)).
- **A candidate must be provably better.** Its exact or upper-bound figure must beat the incumbent's exact figure, or the incumbent stays. Inside a loop or branch only the changed part is compared, since the rest runs equally often. A smaller depth counts there only if no entry in the part's path table grows.
- **Logical and executed gates.** Count a portable Pauli gate, Pauli rotation, projection or projector rotation as its own operation. Report the chosen gates and patch costs separately at preparation ([ADR 0041](0041-prepare-gate-circuits-for-the-actual-deployment.md)).
- **Communication is not a number.** **Opaque communication** stays an ordered record that must match exactly. It records the routine, its qubits and its repeat count instead of every gate.
- **The independent count walks every gate.** The counter in `quest-cfd` moves into the tests as the check on small cases ([ADR 0002](0002-independent-verifiers-are-deliberate-duplication.md)). Production code uses the summary.

## Considered Options

- **Key counts by operation and number of controls**, as the design review proposed, and shift every key when a control is added. This miscounted 288 of 4,000 random routines, all because of conjugations. It also cannot price negative controls.
- **Report depth as an upper bound by adding up steps.** For a 20-qubit ladder repeated 50 times this gives 2,850 layers, and the true depth is 351.
- **Keep a separate walk for each score.** Each would need its own rules for routines, repeats and conjugations, and they would drift.
- **Guess how often a loop runs.** Search would then depend on numbers nobody supplied.

## Consequences

- A path table has one entry for each pair of a routine's qubits. That is small for any register QuEST can simulate.
- The **logical estimate** still counts a call as one operation. It reads the routine's own body and does not open the calls.
- Two QSVT examples that copy the `quest-cfd` counter switch to the summary.

Decided in [How do costs compose without expanding a program?](https://github.com/eessmann/quest-rs/issues/119).
