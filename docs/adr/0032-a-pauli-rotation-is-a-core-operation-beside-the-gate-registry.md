# Pauli gates and rotations are portable operations beside the gate registry

A Pauli rotation is exp(−iθP/2) for a **Pauli string** P. Expanding it into CNOTs in the front end hides the structure that merging, reordering and Trotter formulas depend on. The gate registry is a fixed table of gates with a set number of qubits, and 28 source files use its gate kinds. A rotation carries a string of any length, so we make it a core operation of its own, holding a string and an angle that stays exact when its inputs are.

## Decision

- **Direct application.** A Pauli gate applies the tensor product P. Keep I, X, Y and Z and arbitrary strings portable. Identity is a no-op. A direct product is self-adjoint. A π rotation implements −iP, so substituting it for P without restoring the phase is wrong under control.
- **Rotation.** A rotation with two or more non-identity letters acts on exactly those qubits. A rotation with one non-identity letter is `rx`, `ry` or `rz`. Rotating about an all-identity string gives a global phase of −θ/2, or a phase on the controls. Rewrites treat `rx`, `ry` and `rz` as one-letter rotations.
- **Three exact rewrites ship first.**
  - Rotations on the same string merge by adding angles. A turn of 2π leaves a factor of −1.
  - Two rotations swap when their strings commute, which depends only on how many positions hold two different letters, neither of them I.
  - Moving a Clifford gate past a rotation changes the string and may negate the angle.
- **Independent proof.** `quest-math` checks each rewrite letter by letter with its own exact 2×2 and 4×4 matrices. The cost grows with the length of the string, never with the size of the full matrix ([ADR 0002](0002-independent-verifiers-are-deliberate-duplication.md)).
- **Lowering.** Prefer the supported QuEST Pauli string or rotation call with the requested control signs. If that representation cannot address a valid mapped wire or the operation is unsupported, apply the non-identity letters with the same controls or use a rotation ladder with controls on its middle `rz`. Each leaf must fit. Invalid wires still fail. Other backends can use the same decompositions ([ADR 0041](0041-prepare-gate-circuits-for-the-actual-deployment.md)).
- **OpenQASM.** Emit standard gates for direct products. Export each rotation string as a named `gate` holding its ladder. Import the equivalent gates without special name recognition. Support checked Rust construction and reuse `circuit!` routine captures.
- **Tests** compare full complex amplitudes for direct products and rotations with a dense reference and no phase alignment, for every string of up to three letters, both signs and every state of up to two controls. Both lowerings are covered, and the tests must fail on a wrong sign and on values that are not numbers.

## Considered Options

- **Add a registry entry with a payload.** Every use of a gate kind would then have to allow for a gate with no fixed size, for the sake of one operation.
- **Replace `rx`, `ry` and `rz` with one-letter rotations.** This would be more uniform, but would rename gates that OpenQASM, the native recipes and most tests already use. Treating them as rotations inside rewrites gives the same benefit.
- **Call QuEST's own Trotter function.** It hides the rotations from every pass, may permute terms at random, and uses a different sign and scale.
- **Recognise our exported gates by name on import.** The meaning of a file would then depend on what its gates are called.

## Consequences

- In a **cost summary** distinguish direct products from rotations and record their support. Count executed gates separately.
- QuEST's header leaves the controlled gadget undocumented. QuEST 4.3.0 matched a dense reference in 1,854 cases on the CPU, with and without controls. GPU and MPI have not been checked.

Extended by [ADR 0041](0041-prepare-gate-circuits-for-the-actual-deployment.md) and [the Pauli specification](https://github.com/eessmann/quest-rs/issues/144).

Decided in [How does a Pauli rotation become a core gate and reach QuEST?](https://github.com/eessmann/quest-rs/issues/116).
