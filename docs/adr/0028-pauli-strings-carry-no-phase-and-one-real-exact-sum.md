# Pauli strings carry no phase, and there is one real, exact sum

The compiler and the QSVT encodings share two Pauli types, in the `pauli` module of `quest-language`. A **Pauli string** is its letters only. Multiplying two strings returns a power of i beside the resulting string, and a minus sign moves into the rotation angle, because R₋ₚ(θ) = Rₚ(−θ) exactly, global phase included. Every string is therefore a valid rotation axis. A **Pauli sum** has exact rational weights, so it is always Hermitian, and every finite binary64 weight converts to it without loss.

## Considered Options

- **Store iᵏ in the string and add a `PauliAxis` type for Hermitian ones**, as stabilizer tools often do: rejected because it makes strings such as iX representable only for rotations to reject them, and a sum would have to strip the phase before it could compare two strings.
- **Separate complex, Hermitian and commuting sum types:** rejected because nothing needs a complex sum. The commutator i[A, B] of two real sums is real, and any square matrix splits into two real sums as H + iK. Whether all terms commute is a check on a sum.
- **Binary64 weights:** rejected because rounding leaves small imaginary weights when a Hermitian matrix is decomposed, which would force a tolerance into the Hermitian check.
- **Symbolic weights:** rejected because `Angle` cannot multiply a symbolic weight by a symbolic time.

## Consequences

- Code that multiplies strings, or conjugates one by a Clifford gate, must carry the returned power of i or sign itself.
- A symbolic parameter may enter through the evolution time but not through a weight.
- A sum's canonical order only identifies the sum. A product formula takes its term order explicitly, because that order changes the circuit.
- `quest-math` never imports these types. It checks them against its own matrices ([ADR 0002](0002-independent-verifiers-are-deliberate-duplication.md)).

Decided in [Which Pauli types does the workspace share, and where do they live?](https://github.com/eessmann/quest-rs/issues/112).
