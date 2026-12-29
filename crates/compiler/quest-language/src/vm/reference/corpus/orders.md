# Linear execution under different instruction orders

[The corpus inventory](README.md) covers complete sources, generated
families, builder fixtures and the book's includes. Each execution row
uses one program and one set of classical inputs. Each start within a row
fixes the register representation, initial state and sampling seed.
Numerical fixtures report separate rows for vectors and density matrices,
in that order. This keeps channel support specific to the register type.
Each row counts its orders independently. Splitting a mixed row leaves
its total starts and starts times changed orders unchanged.

[The runner](runner.rs) executes each start before promotion. It compares
that observation with direct execution and prepared replay of the verified
linear program in its original order and every changed order. Each candidate
has its own verification and dispatch publication. Success requires the full
complex state within `2e-12` absolute error per entry, including global
phase, and identical typed outputs, signed zeros, steps and counts.
Both outcomes require the same ordered measurement and reset events
and random stream position.
Failure compares the first cause, source span, block, call context and
completed effects. An instruction index must identify a source operation
at that span in the candidate. No failed register is read.

For the builtin `pow(0) @ cx q[i], q[j]` on two qubits with `i = 1` and
`j = -1`, the reference must succeed. Both linear runs must report
`Alias` on the gate without consuming a draw. A bad bound still takes
precedence, and zero-power user gate calls keep their previous checks.

## Ordering and controls

[The test walk](orders.rs) picks ready instructions within each block
using ChaCha seeded with 32 copies of byte 18 or 180. The first choice with
alternatives must change the order. Later choices can use any ready
instruction. The walk follows classical values, memory versions and every
linear use including the order token. All reads of a memory version precede
its replacement. Calls stay in sequence and takes and puts remain between
the same calls to preserve whole registers. Block edges, slot positions and
terminators stay fixed. Identity orders and duplicate permutations within a
row do not count. A failing replay reports the seed and original instruction
ordinals for each changed block.

[Two negative controls](runner/controls.rs) deliberately reverse just the
first two ordered effects and rethread the order token. Both changed programs
must verify. On seed 0 the sampled output flips from 1 to 0. Moving a reset
past a division by zero changes the completed reset count from 1 to 0 and
changes the random stream position. Both comparisons must detect the change.
The same permutations with stale tokens must fail verification.

## Reproduction

Run from the repository root in a configured build environment.

```sh
mkdir -p target
cargo test --locked -p quest-language --all-features --lib vm::reference::corpus \
  -- --show-output > target/corpus-output.log
awk '/^corpus / {
    split($(NF-2), s, "=")
    split($(NF-1), o, "=")
    split($NF, g, "=")
    k = ($2 == "Complete" || $2 == "ZeroPowerAlias") ? $2 : "Failure"
    rows[k]++
    starts[k] += s[2]
    orders[k] += o[2]
    gates[k] += g[2]
    moved[k] += s[2]*o[2]
} END {
    for (k in rows) print k, rows[k], starts[k], orders[k], gates[k], moved[k]
}' target/corpus-output.log
```

The [published path record](../../../../../../../docs/verification/2026-12-26-linear-ssa.md#published-execution)
records the smaller inventory at `784c7ee`, including
the [dense 64-qubit Clifford examples](generated/wide.md) and
[numerical cases](numerical.md). The final count printed by the command
is the sum of starts times distinct changed orders across rows. Both
start counts run once directly and once prepared.
