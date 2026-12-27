# Typed builders and verified SSA

The typed Rust builder makes common category errors unrepresentable in its API. An integer local accepts an integer expression of its declared width; a loop requires a boolean expression; a quantum reference cannot initialize a classical local. Const width markers are still checked: unsupported widths do not become valid because they appear as Rust generic arguments.

```rust
{{#include ../../../crates/compiler/quest-compile/tests/tutorials.rs:typed_builder}}
```

The closure constructs a loop body once. It does not execute the quantum loop in Rust. Reads in its condition and body become language expressions referring to the same local; the interpreter evaluates them as execution proceeds. Handles carry builder ownership, and attempts to mix handles from separate builders return errors. Hygienic internal names preserve handle identity across lexical shadowing.

`ProgramBuilder::finish` uses the same semantic admission as parsed text. `TypedModule` and `VerifiedProgram` are published only after independent checking. A typed handle is useful early evidence, but it does not bypass independent validation of the completed program.

## Scalar SSA and effects

SSA assigns every classical value once. A branch join passes values as block arguments instead of mutating a hidden scalar slot. A loop header receives the initial scalar values from its entry edge and updated values from its back edge. These block arguments represent loop-carried state explicitly.

Arrays and aliases retain storage identities. The memory state orders classical storage accesses. Gates carry their own quantum dependencies. Repeated gates are separate occurrences even when their source operands are identical.

Terminating a block means installing its outgoing control-flow instruction. **Sealing** a block means declaring that all incoming edges are known. A loop can need a terminated entry block while its header remains unsealed until the back edge is built. Conflating these states loses predecessor information and can create incorrect joins.

## Linear qubits

Keep writing OpenQASM, `circuit!` and Rust builders as usual. **Prefer one
register** like `qubit[64] q;` when many qubits pass through the same control
flow. In the verification example, 200 conditionals create 600 blocks after
entry. A single register costs 600 quantum block arguments. Declaring 64
individual qubits costs 38,400, even though most just pass through. Both
forms also have one order token per block. Register elements can still
participate in independent gates.

Promotion turns each quantum operand into a **linear value**. For example,
`h q[0]; cx q[0], q[1];` consumes the initial value of qubit 0 once, then
feeds its new value and the initial value of qubit 1 to CX. CX produces two
new values, one per position. Each value has exactly one use on each path.
Linear values stay in the block that defines them. At a branch, the chosen
successor receives the current whole registers as fresh block arguments.
The same rule applies around loops. A call receives and returns individual
qubits or whole registers, preserving their positions. Swapping two qubits
takes a gate.

A register is one value. A **take** at known positions produces the selected
qubits and a register recording which elements are out. The matching **put**
restores the latest versions to those positions. Verification checks both
statically. A call on one element leaves the remainder in the caller.

For a run-time operation like `cx q[i], q[i+1];`, a single **checked take**
covers the operands together, even across registers. It checks bounds before
distinctness. A bad index or two selections of the same qubit cause a
[classical failure](runtime.md#failure-order-and-optimization) at the source
operation. The check runs every time, including for a zero repetition count.
For example, on a two-qubit register `pow(0) @ cx q[i], q[j];` with `i = 1`
and `j = -1` now reports `Alias`. Both select the last element. Earlier
versions skipped that distinctness check for zero-power builtins. The put
uses the saved positions without evaluating another index and cannot fail.

One **order token** sequences measurements, resets, possible classical
failures and calls containing them. This preserves seeded samples and the
first classical failure. Token order contributes nothing to circuit depth.
Two independent measurements can occupy the same layer even though the
interpreter samples them in order.

## Independent verification

The verifier checks ownership, types, control flow, dominance, storage
accesses, interfaces and resource bounds. It checks linear uses once per
block, including matching takes and puts and the positions crossing each
edge. It derives independently which operations need the order token.
An SSA value from another program fails even when its numeric index matches.

Owned qubit allocation is hoisted into the entry block without making source declarations forward-visible. Qubit declarations in subroutines or nested blocks are rejected. Dynamic quantum and array indices remain executable operations with checked bounds. Unknown dynamic alias overlap is resolved at execution using actual storage locations.

`VerifiedProgram` exposes immutable IR for inspection and interpretation. Converting an untrusted IR into a verified program requires the verifier again. Optimizers publish transformed programs only after this independent verification succeeds.

## Working with the low-level API

`quest_language::ssa::Program` is the mutable linear candidate.
`Program::verify(limits)` consumes it and publishes a `VerifiedProgram`.
Calling `into_unverified()` on that snapshot lets you edit it and submit it
for verification again. Promotion errors stop compilation. Backends still
receive physical qubit indices.

To migrate a pass from the removed `QuantumFlow` and `Block::quantum_dag()` APIs,
read `Instruction::linear_operands` and `linear_results` in position order.
The optional `order` field is separate. The `linear_uses()` and
`linear_definitions()` iterators include the token last when present. Follow
`Block::linear_arguments` and `linear_outputs` at block boundaries.
`Block::successors()` pairs each classical edge with the outgoing linear
values. A branch passes them only to its chosen successor.

Use one `value_allocator(limits)` per edit. `allocate(Type)` issues a
classical `ValueId` and `allocate_linear(LinearType)` issues a distinct
`LinearId`, each together with its type. They share one allowance for new
values. The verifier charges block arguments and instruction results,
including linear values, against the compile node limit. Recheck custom
limits when moving to the [version 7 format](optimization.md#source-and-compiled-artifacts).
