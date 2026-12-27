# Numerical payloads and captured circuits

Run these checks from the workspace root in the configured shell.

~~~sh
cargo nextest run --locked -p quest-language --all-features -E 'test(vm::reference::corpus)'
cargo test --locked -p quest-compile --all-features --test compile_fail
cargo test --locked -p quest-rs --test runtime density_channel_reset_and_classical_branch_are_effectful
~~~

## Where the inputs come from

The language unit tests depend on the compiler only for testing. This lets
[the fixtures](numerical/mod.rs) call the real `circuit!`, `ProgramBuilder`
and finite import APIs. Cargo builds a separate language library for the
frontend. The tests transfer the original syntax through Serde, admit it
again in the test crate, and pass the actual binary64 captures to all three
runs. They borrow the retained numerical and oracle banks directly.
The comparison starts from the original syntax of each structured program.
Some tests import an already optimized or synthesized finite region. Both
interpreters receive that same import. Neither interpreter derives its input
from the other's executable instructions or saved SSA.

[The macro fixtures](numerical/captures.rs) match the token trees discovered
by the repository test. Each matching invocation evaluates the Rust
expressions in scope. A new body without a matching fixture fails the test.
For the macro adapter's parser test the placeholders `first()` and
`second()` have no Rust definitions. The execution fixture binds them
to 0.125 and −0.375 radians respectively. The original tests still check
capture order, macro source tracking and one-time evaluation.

| Occurrences in the Cap column | Required outcome |
| --- | --- |
| 34 | Complete on state vectors and density matrices. The dynamic target also has out-of-bounds and alias rows. Both values of the oracle branch input run. |
| 2 | Refuse an exact inverse through a wrapper and a negative run-time power of a numerical oracle during execution. |
| 2 | Reject a nonfinite scalar capture during construction. |
| 1 | Refuse a mismatched oracle width during verification. |
| 3 | Match the UI sources for bad scalar type, bad oracle type and direct inverse. The compiler's compile-fail suite checks the actual diagnostics. |

## What is checked

The [runner](runner.rs) executes the same input before promotion, directly
after promotion and with prepared dispatch, including verified [alternative
orders](orders.md). Every runnable macro uses every basis column and a
superposition of the all-zero and all-one columns with relative phase i.
All entries are compared with absolute tolerance `2e-12`. Neither global
phase nor the gain of the deliberately amplified worker fixture is removed.

[The dense backend](numerical/dense.rs) handles up to eight qubits. It embeds
each ordered local matrix into the selected physical sectors, walks retained
oracle bodies in the required direction and sums Kraus contributions from
the same incoming density matrix. State-vector reset samples and clears a
bit. Density reset traces it out and puts it in state zero without a draw.
Failures compare cause, location, context, progress and random stream
position, leaving the register unread.

[Constructed numerical programs](numerical/constructed/mod.rs) include
the prepared-reuse book example at both bindings, distinct and shared
controlled matrices, nested oracles and adjoints, measurements writing a
shared bit, and the signed matrix and channel between T and Tdg. They use
every basis column through four qubits and a uniform superposition on every
width to populate all signed control sectors. Standard cases above four
qubits also assign a distinct phase to each basis component, so a
permutation changes the state. For the two six-qubit swap profiles a
known answer sends column 0 to column 1. A second input carries amplitudes
½, −½, i/2 and −i/2 in columns 1, 2, 32 and 34. They must appear in
columns 0, 2, 33 and 34 respectively, exercising both control polarities
and unchanged columns. Both inputs run on vectors and density matrices.

Density comparisons run through six qubits. Channels require density
matrices. The two zero-matrix
cases require measurement or reset to fail on a state vector. The 144
[QSVT inputs](numerical/constructed/transform.rs) use state vectors, the
original deterministic angle stream, both projector choices, all twelve
degrees, both orientations and three control settings. The test-only
dependencies construct the actual oracle bodies without native execution.

For the [language fixtures](numerical/constructed/raw.rs) that specify only
bank indices, the test provides an H oracle, a negatively controlled phased
flip for matrix slots and a phase of 0.375 for the finite fragment. These
cases run all basis columns in both representations.

Known answers cover a two-target signed matrix on all 16 columns, a nested
controlled adjoint through both finite and macro inputs, and measurement
feedback across a remapped finite import. Damping one half of a phased Bell
pair leaves populations 0.5, 0.32 and 0.18 and coherence −0.3i between
indices 0 and 3. The native runtime test separately requires admission to
reject the state vector unchanged before the first gate, then runs the same
prepared channel on a density matrix.
