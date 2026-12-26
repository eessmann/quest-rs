# Complete states of the 64-qubit H and CX programs

Run the [generated example tests](../generated.rs) from the workspace root.

```sh
cargo test --locked -p quest-language --all-features --lib vm::reference::corpus::generated:: -- --nocapture
```

Both programs use the [original example generators](../../../../../examples/verify_ssa/sources.rs).
The adjacent loop declares an unused integer input `pivot`, supplied as 31.
The [corpus runner](../runner.rs) starts each program from the zero state and
from the equal superposition of all zeros and all ones with relative phase i.
It compares the pre-promotion run with direct and prepared linear execution
in the original order and in each of the [two verified walks](../orders.md).
This adds four reference runs, twelve direct runs and twelve prepared runs.
Both programs must finish with identical outputs, step and qubit counts.
Neither samples or resets, so there are no random draws.

| Program | H | CX | Occupied indices per real column | Changed orders | Changed gate orders |
| --- | ---: | ---: | ---: | ---: | ---: |
| Straight line, generator seed 171 | 2,568 | 2,432 | 2^64 | 2 | 2 |
| 60 loops of 63 adjacent pairs | 3,780 | 3,780 | 2^60 | 2 | 0 |

## What the equality test proves

The [test backend](wide.rs) represents a normalized real column by 64
independent commuting signed Pauli generators and a signed nonzero entry.
The X masks span the support relative to that entry. If their rank is r,
all occupied amplitudes have magnitude 2^(-r/2). Generator signs and Z
masks give the relative signs. Each gate conjugates the generators and
updates the tracked entry, including any cancellation under H.

Equal reduced generator sets fix the same one-dimensional space. Comparing
the sign at the same occupied index fixes the remaining global sign.
Since H and CX are real, the complex start is the sum of two such columns
with weights 1/√2 and i/√2. Both columns must match exactly. This checks
every amplitude algebraically, including zeros, without enumerating the
support or adjusting phase.

The controls check a complete two-qubit complex vector by hand and all
16 four-qubit basis columns against the independent matrix calculations
in [vector.rs](../vector.rs). H CX H on |11⟩ produces −|11⟩. That comparison
must fail even though the stabilizers and probabilities agree.

The backend only covers H and positive-control CX on up to 64 qubits.
It rejects other requests. The wide comparisons cover two starts per program.
They exercise the interpreters with a common exact backend and do not
test native kernels or rounding.
