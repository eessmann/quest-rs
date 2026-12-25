# A Pauli rotation is a core operation beside the gate registry

A Pauli rotation is exp(−iθP/2) for a **Pauli string** P. Expanding it into CNOTs in the front end hides the structure that merging, reordering and Trotter formulas depend on. The gate registry is a fixed table of gates with a set number of qubits, and 28 source files use its gate kinds. A rotation carries a string of any length, so we make it a core operation of its own, holding a string and an angle that stays exact when its inputs are.

## Decision

- **One form.** A string with two or more letters is a Pauli rotation on exactly those qubits. A string with one letter is `rx`, `ry` or `rz`. An all-identity string is a global phase of −θ/2, or a phase on the controls. Rewrites treat `rx`, `ry` and `rz` as one-letter rotations.
- **Three exact rewrites ship first.**
  - Rotations on the same string merge by adding angles. A turn of 2π leaves a factor of −1.
  - Two rotations swap when their strings commute, which depends only on how many positions hold two different letters, neither of them I.
  - Moving a Clifford gate past a rotation changes the string and may negate the angle.
- **Independent proof.** `quest-math` checks each rewrite letter by letter with its own exact 2×2 and 4×4 matrices. The cost grows with the length of the string, never with the size of the full matrix ([ADR 0002](0002-independent-verifiers-are-deliberate-duplication.md)).
- **Lowering.** QuEST gets one call to its Pauli gadget with signed controls. Preparation rejects a qubit beyond the 64 that QuEST's string type can hold. Every other backend gets a CNOT ladder by default, in which only the middle `rz` takes the controls.
- **OpenQASM.** Each distinct string is exported as a named `gate` holding its ladder. Importing that file gives the ladder and not the rotation. We add no syntax. Rust code uses a builder method.
- **Tests** compare full complex amplitudes with a dense reference and no phase alignment, for every string of up to three letters, both signs and every state of up to two controls. Both lowerings are covered, and the tests must fail on a wrong sign and on values that are not numbers.

## Considered Options

- **Add a registry entry with a payload.** Every use of a gate kind would then have to allow for a gate with no fixed size, for the sake of one operation.
- **Replace `rx`, `ry` and `rz` with one-letter rotations.** This would be more uniform, but would rename gates that OpenQASM, the native recipes and most tests already use. Treating them as rotations inside rewrites gives the same benefit.
- **Call QuEST's own Trotter function.** It hides the rotations from every pass, may permute terms at random, and uses a different sign and scale.
- **Recognise our exported gates by name on import.** The meaning of a file would then depend on what its gates are called.

## Consequences

- In a **cost summary** a Pauli rotation is one operation, keyed also by how many letters it has.
- QuEST's header leaves the controlled gadget undocumented. QuEST 4.3.0 matched a dense reference in 1,854 cases on the CPU, with and without controls. GPU and MPI have not been checked.

Decided in [How does a Pauli rotation become a core gate and reach QuEST?](https://github.com/eessmann/quest-rs/issues/116).
