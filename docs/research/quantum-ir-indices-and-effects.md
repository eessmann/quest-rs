# Run-time qubit indices and effect order in shipping quantum IRs

Research for [issue 110](https://github.com/eessmann/quest-rs/issues/110).
Sources were read on 2026-12-25 at the commits below. Nothing was built or run.
Text marked **Inference** is this note's own reasoning; everything else is what
the linked source says.

| Project | Commit read | Quantum form |
| --- | --- | --- |
| [HUGR](https://github.com/quantinuum/hugr/tree/c2d41866476be1ed99af738f3d5f4c20b272d67a) | `c2d4186` | linear values in a dataflow graph |
| [Guppy](https://github.com/quantinuum/guppylang/tree/d58fc8b755969bb5b9c19167e67a4786b5c53740), compiles to HUGR | `d58fc8b` | places in the source, linear values in HUGR |
| [tket2](https://github.com/quantinuum/tket2/tree/9ff1a5b2bc2fba4ed9fe5888bce5f477e2ef144b), optimizes HUGR | `9ff1a5b` | same as HUGR |
| [CUDA-Q](https://github.com/NVIDIA/cuda-quantum/tree/b6b6952e1bb290e173f1a401ec92406ed647d45a), Quake dialect | `b6b6952` | `ref` (reference) and `wire` (linear value), mixed |
| [MQT Core](https://github.com/munich-quantum-toolkit/core/tree/ce40dd6fe0061c949415e31a450f856943a74078), QC, QCO and QTensor dialects | `ce40dd6` | QC is reference form; QCO and QTensor are linear |
| [Catalyst](https://github.com/PennyLaneAI/catalyst/tree/83edb2b1266de653d19511262c1ca99833c96fbd), `quantum` and `qref` dialects | `83edb2b` | `qref` is reference form; `quantum` is value form |

Terms used here:

- A **clash** is two operands of one operation that name the same qubit.
- A **trap** is a run-time failure that stops the program.
- **Take** and **put** move one qubit out of, and back into, a register value.

## Answer

No project proves in general that two run-time indices differ. Each does one of
four things:

1. **Trap when the element is taken (HUGR, Guppy).** The register is a linear
   value with one "taken" bit per element. A take tests the bounds and the bit.
2. **Call it a precondition (MQT).** Take and put are linear operations, but
   bounds and distinctness are the program's duty. The compiler rejects only the
   clashes it can see.
3. **Stay in reference form (Quake).** One run-time index keeps every qubit of
   that register in memory form. One simple loop shape is the exception.
4. **Thread the whole register, then test late (Catalyst).** A run-time index
   carries the whole register value. Distinctness is tested at subroutine calls
   and again inside the runtime's named gates.

Where qubits are linear, joins are simple: values cross them only as arguments
and results, and the use check is cheap. Order is a separate matter. Of these
projects only Guppy has a full scheme, with one order chain per kind of effect.

**For quest-rs:** make the register one linear value. Take *all* run-time
operands of a gate in one instruction, which tests bounds and distinctness once
and may trap. Put them back with an instruction that cannot trap. No project
ships exactly this; it combines HUGR's checked take with MQT's rule that a qubit
returns to its own slot. [Options for quest-rs](#options-for-quest-rs) gives the
rules and what would make this wrong.

## 1. Run-time indices

### HUGR and Guppy: a mask and a trap

HUGR's `borrow_array` is linear even when its elements are copyable
([source](https://github.com/quantinuum/hugr/blob/c2d41866476be1ed99af738f3d5f4c20b272d67a/hugr-core/src/std_extensions/collections/borrow_array.rs#L50-L52)).
The [specification](https://github.com/quantinuum/hugr/blob/c2d41866476be1ed99af738f3d5f4c20b272d67a/specification/stdlib.md#L263-L273)
defines both operations with a run-time index:

> Borrow an element from the array at the given index. The element already being
> borrowed should result in a panic.

> Return an element to the array at the given index. There already being an
> element at this index should result in a panic.

The LLVM lowering keeps
"[a bit-packed mask storing which array elements have been borrowed](https://github.com/quantinuum/hugr/blob/c2d41866476be1ed99af738f3d5f4c20b272d67a/hugr-llvm/src/extension/collections/borrow_array.rs#L3-L9)".
Each `borrow` and `return` emits a bounds check and then a mask check
([source](https://github.com/quantinuum/hugr/blob/c2d41866476be1ed99af738f3d5f4c20b272d67a/hugr-llvm/src/extension/collections/borrow_array.rs#L1578-L1608)).
The messages are "Index out of bounds", "Array element is already borrowed" and
"Array already contains an element at this index"
([source](https://github.com/quantinuum/hugr/blob/c2d41866476be1ed99af738f3d5f4c20b272d67a/hugr-llvm/src/extension/collections/borrow_array.rs#L57-L70)).

Guppy lowers every linear subscript this way. A clash therefore traps when the
second operand is taken, before the gate runs:

- [Test](https://github.com/quantinuum/guppylang/blob/d58fc8b755969bb5b9c19167e67a4786b5c53740/tests/integration/test_array.py#L175-L177):
  `foo(qs[i], qs[i])  # Will panic at runtime`.
- [Test](https://github.com/quantinuum/guppylang/blob/d58fc8b755969bb5b9c19167e67a4786b5c53740/tests/integration/test_array.py#L715-L716):
  "Arguments are borrowed left to right".
- At compile time Guppy compares literal indices only. The check deliberately
  skips "[Dynamic indices: array[i] where i is a variable](https://github.com/quantinuum/guppylang/blob/d58fc8b755969bb5b9c19167e67a4786b5c53740/guppylang-internals/src/guppylang_internals/checker/linearity_checker.py#L956-L960)".
- The unit taken is a whole element, so two different fields of one element
  clash falsely:
  `foo(ss[0].q1, ss[0].q2)` has the comment
  "[This will panic at runtime :(](https://github.com/quantinuum/guppylang/blob/d58fc8b755969bb5b9c19167e67a4786b5c53740/tests/integration/test_array.py#L206-L209)".

### MQT: a program precondition

`qtensor.extract` consumes the register and returns the qubit with the remaining
register. `qtensor.insert` puts it back. Both accept a run-time index
([source](https://github.com/munich-quantum-toolkit/core/blob/ce40dd6fe0061c949415e31a450f856943a74078/mlir/include/mqt/Dialect/QTensor/IR/QTensorOps.td#L141-L209)):

> Insertion preserves qubit identity; it cannot move a qubit between slots or
> replace another qubit. Dynamic index equality is a program precondition.

The [resource rules](https://github.com/munich-quantum-toolkit/core/blob/ce40dd6fe0061c949415e31a450f856943a74078/docs/mlir/index.md#L99-L106)
say the same of bounds and distinctness, and that conversions "do not prove
arbitrary index relationships or insert runtime checks".

What it does check:

- The verifier rejects a second take of the same constant, or of the same SSA
  index value, while the first is out
  ([source](https://github.com/munich-quantum-toolkit/core/blob/ce40dd6fe0061c949415e31a450f856943a74078/mlir/lib/Dialect/QCO/Utils/LinearityUtils.cpp#L262-L276)).
- QC to QCO rejects operands with the same constant index or the same index
  computation
  ([source](https://github.com/munich-quantum-toolkit/core/blob/ce40dd6fe0061c949415e31a450f856943a74078/mlir/lib/Conversion/QCToQCO/QCToQCO.cpp#L395-L426)).
- QCO to QC must prove that a qubit returns to its own slot, or it fails with
  "[cannot prove restoration to the original register slot](https://github.com/munich-quantum-toolkit/core/blob/ce40dd6fe0061c949415e31a450f856943a74078/mlir/lib/Conversion/QCOToQC/QCOToQC.cpp#L110-L118)".
- Its own simulator does track taken slots and reports
  "[qtensor element has already been extracted](https://github.com/munich-quantum-toolkit/core/blob/ce40dd6fe0061c949415e31a450f856943a74078/mlir/lib/Dialect/QCO/Utils/DDFunctionality.cpp#L1980-L2002)".
  Its insert tests the bounds but not the slot
  ([source](https://github.com/munich-quantum-toolkit/core/blob/ce40dd6fe0061c949415e31a450f856943a74078/mlir/lib/Dialect/QCO/Utils/DDFunctionality.cpp#L2003-L2020)).

### Quake: run-time indices stay in reference form

`quake.extract_ref` takes an optional run-time index and returns a `ref`
([source](https://github.com/NVIDIA/cuda-quantum/blob/b6b6952e1bb290e173f1a401ec92406ed647d45a/cudaq/include/cudaq/Optimizer/Dialect/Quake/QuakeOps.td#L208-L229)).
There is no put, because "extracting a `ref` at the same index multiple times
yields copies of the same quantum memory reference"
([source](https://github.com/NVIDIA/cuda-quantum/blob/b6b6952e1bb290e173f1a401ec92406ed647d45a/cudaq/include/cudaq/Optimizer/Dialect/Quake/QuakeTypes.td#L179-L188)).
The verifier compares only constant indices with a known size
([source](https://github.com/NVIDIA/cuda-quantum/blob/b6b6952e1bb290e173f1a401ec92406ed647d45a/cudaq/lib/Optimizer/Dialect/Quake/QuakeOps.cpp#L885-L902)).
The [specification](https://github.com/NVIDIA/cuda-quantum/blob/b6b6952e1bb290e173f1a401ec92406ed647d45a/docs/sphinx/specification/quake-dialect.md#L168-L172)
states the position:

> Reference semantics remains useful for dynamically sized collections and
> runtime-selected elements.

I found no rule in the dialect for a run-time clash. The verifier for QIR
profiles rejects "[uses same qubit as multiple
operands](https://github.com/NVIDIA/cuda-quantum/blob/b6b6952e1bb290e173f1a401ec92406ed647d45a/cudaq/lib/Verifier/QIRLLVMIRDialect.cpp#L96-L121)",
but only for operands that are visibly the same. The rest is left to the
execution layer:

- The QIR runtime checks bounds:
  "[Provided index [{}] >= array size [{}]](https://github.com/NVIDIA/cuda-quantum/blob/b6b6952e1bb290e173f1a401ec92406ed647d45a/runtime/nvqir/QIRTypes.cpp#L82-L89)".
- C++ library mode does not:
  [`return qudits[idx];`](https://github.com/NVIDIA/cuda-quantum/blob/b6b6952e1bb290e173f1a401ec92406ed647d45a/runtime/cudaq/qis/qvector.h#L72-L73).
- The `qpp` simulator rejects a clash:
  "[control and target qubits must be distinct](https://github.com/NVIDIA/cuda-quantum/blob/b6b6952e1bb290e173f1a401ec92406ed647d45a/runtime/nvqir/qpp/QppInPlaceGates.h#L109-L118)".
  I did not survey the other simulators.

### Catalyst: whole register, late tests

The front end now emits `qref`
([changelog](https://github.com/PennyLaneAI/catalyst/blob/83edb2b1266de653d19511262c1ca99833c96fbd/doc/releases/changelog-dev.md#L2045-L2056)),
and a pass converts it to `quantum`. For a run-time index it extracts just before
each use and inserts just after
([source](https://github.com/PennyLaneAI/catalyst/blob/83edb2b1266de653d19511262c1ca99833c96fbd/mlir/lib/QRef/Transforms/value_semantics_conversion.cpp#L567-L570)).
`quantum.extract` returns only the qubit, not a remaining register
([source](https://github.com/PennyLaneAI/catalyst/blob/83edb2b1266de653d19511262c1ca99833c96fbd/mlir/include/Quantum/IR/QuantumOps.td#L195-L217)),
so a register value may be read many times and is not linear.

Clashes are handled at three times:

- **Compile time.** The same constant, or the same SSA index value, twice in one
  operation is an error
  ([test](https://github.com/PennyLaneAI/catalyst/blob/83edb2b1266de653d19511262c1ca99833c96fbd/mlir/test/QRef/SemanticConversion/TestAliasingWires.mlir#L100-L126)).
  Otherwise: "[A static and a dynamic index on the same register cannot be
  compared at compile time and are not rejected
  here](https://github.com/PennyLaneAI/catalyst/blob/83edb2b1266de653d19511262c1ca99833c96fbd/mlir/lib/QRef/Transforms/value_semantics_conversion.cpp#L1030-L1031)".
- **Subroutine call.** The pass emits an assertion before the call:
  "[Can only call subroutines with non aliasing qubits](https://github.com/PennyLaneAI/catalyst/blob/83edb2b1266de653d19511262c1ca99833c96fbd/mlir/lib/QRef/Transforms/value_semantics_conversion.cpp#L1197-L1238)".
  It sets one bit per index in a 64-bit word and counts the bits.
  **Inference:** that is reliable only for indices below 64.
- **Gate.** Named multi-qubit gates in the runtime test their operands first:
  "[Control and target qubit operands must be distinct](https://github.com/PennyLaneAI/catalyst/blob/83edb2b1266de653d19511262c1ca99833c96fbd/runtime/lib/capi/RuntimeCAPI.cpp#L579-L586)".
  [`MultiRZ`](https://github.com/PennyLaneAI/catalyst/blob/83edb2b1266de653d19511262c1ca99833c96fbd/runtime/lib/capi/RuntimeCAPI.cpp#L760-L773)
  passes its wires to the device without that test.

Bounds are tested in the runtime
([source](https://github.com/PennyLaneAI/catalyst/blob/83edb2b1266de653d19511262c1ca99833c96fbd/runtime/lib/capi/RuntimeCAPI.cpp#L1114-L1131)).
With automatic qubit management an index past the end grows the register instead.

## 2. Joins and calls

| | Rule for a linear value | What the verifier does |
| --- | --- | --- |
| HUGR | Each linear output has exactly one edge. Only copyable values may cross basic blocks by dominance; linear ones must be block inputs and outputs. | Counts links on each port. |
| Guppy | Same, after a source-level check. Borrowed arguments count as used at the exit. | Checks each basic block, then runs liveness over the control-flow graph. |
| Quake | One use, or none. One branch may pass a value to both successors. Several branches may pass it to the same block argument. | Counts uses of each result. Does not look at the control-flow graph. |
| QCO | Exactly one use, including block arguments. Registers must be complete at every boundary. Quantum results match quantum arguments by position. | Counts uses, then walks once to track origins and taken slots. |
| Catalyst | None found for `quantum` values. | No use-count check found in the `Quantum`, `QRef`, `Catalyst` or `PBC` dialects. |

**HUGR.** A linear port "[must have exactly one edge associated with
it](https://github.com/quantinuum/hugr/blob/c2d41866476be1ed99af738f3d5f4c20b272d67a/specification/hugr.md#L98-L102)".
The validator reports `UnconnectedPort` or `TooManyConnections`
([source](https://github.com/quantinuum/hugr/blob/c2d41866476be1ed99af738f3d5f4c20b272d67a/hugr-core/src/hugr/validate.rs#L233-L283)),
and rejects a non-local edge unless its type is copyable
([source](https://github.com/quantinuum/hugr/blob/c2d41866476be1ed99af738f3d5f4c20b272d67a/hugr-core/src/hugr/validate.rs#L473-L485)).
A branch passes a sum of rows plus shared values that must match each successor's
inputs ([specification](https://github.com/quantinuum/hugr/blob/c2d41866476be1ed99af738f3d5f4c20b272d67a/specification/hugr.md#L437-L440)).
A loop feeds all its values back to the top
([specification](https://github.com/quantinuum/hugr/blob/c2d41866476be1ed99af738f3d5f4c20b272d67a/specification/hugr.md#L358-L367)).
**Inference:** the linear rule costs time linear in ports and needs no
dominators and no fixpoint.

**Guppy.** Borrowed arguments are marked "[as implicitly used in the exit
BB](https://github.com/quantinuum/guppylang/blob/d58fc8b755969bb5b9c19167e67a4786b5c53740/guppylang-internals/src/guppylang_internals/checker/linearity_checker.py#L1049-L1053)".
A loop that never ends needs special handling, because no exit returns the
borrowed value
([source](https://github.com/quantinuum/guppylang/blob/d58fc8b755969bb5b9c19167e67a4786b5c53740/guppylang-internals/src/guppylang_internals/checker/linearity_checker.py#L1055-L1072)).

**Quake.** The check is local by choice
([source](https://github.com/NVIDIA/cuda-quantum/blob/b6b6952e1bb290e173f1a401ec92406ed647d45a/cudaq/lib/Optimizer/Dialect/Quake/QuakeOps.cpp#L46-L51)):

> the verifier runs on every operation of a potentially very large function. In
> particular it does not detect hand-written IR where a back edge delivers a value
> defined outside a loop to the loop header again.

It also accepts an unused wire: `v.hasOneUse() || v.use_empty()`
([source](https://github.com/NVIDIA/cuda-quantum/blob/b6b6952e1bb290e173f1a401ec92406ed647d45a/cudaq/lib/Optimizer/Dialect/Quake/QuakeOps.cpp#L72-L94)).
A separate dataflow pass finds double borrows and missing returns for physical
wires. It calls each finding definite or possible, and treats a call as a
"[horizon obstacle](https://github.com/NVIDIA/cuda-quantum/blob/b6b6952e1bb290e173f1a401ec92406ed647d45a/cudaq/include/cudaq/Optimizer/Transforms/Passes.td#L198-L213)".

**QCO.** The [resource rules](https://github.com/munich-quantum-toolkit/core/blob/ce40dd6fe0061c949415e31a450f856943a74078/docs/mlir/index.md#L52-L84)
separate two requirements: "exactly-one-use and positional wire correspondence
are distinct requirements". A register must be whole before it crosses a call,
region or return. The verifier enforces this with one walk and hash maps
([source](https://github.com/munich-quantum-toolkit/core/blob/ce40dd6fe0061c949415e31a450f856943a74078/mlir/lib/Dialect/QCO/Utils/LinearityUtils.cpp#L184-L202)),
and skips that walk for flat programs
([source](https://github.com/munich-quantum-toolkit/core/blob/ce40dd6fe0061c949415e31a450f856943a74078/mlir/lib/Dialect/QCO/Utils/LinearityUtils.cpp#L530-L537)).
**Inference:** this is about linear in program size.

**Catalyst.** Use after release is checked by a pass on the reference form, not
by the verifier. The authors [say why](https://github.com/PennyLaneAI/catalyst/pull/2674):
computing dominance "in the verifier might drop performance by quite a bit".
Recursive quantum subroutines are rejected
([source](https://github.com/PennyLaneAI/catalyst/blob/83edb2b1266de653d19511262c1ca99833c96fbd/mlir/lib/QRef/Transforms/value_semantics_conversion.cpp#L2327-L2330)).

No project publishes a verifier timing that I found.

## 3. Effects

### Order edges in HUGR

An `Order` edge joins two nodes and carries no data. It constrains effects only:
"[side-effects will occur in an order respecting the `Order` edges, but `Order`
edges do not restrict pure functional computation](https://github.com/quantinuum/hugr/blob/c2d41866476be1ed99af738f3d5f4c20b272d67a/specification/hugr.md#L740-L749)".
The [panic rules](https://github.com/quantinuum/hugr/blob/c2d41866476be1ed99af738f3d5f4c20b272d67a/specification/hugr.md#L760-L770)
promise little about a failed run:

> Nodes that are independent of the panicking node may have executed or not, at
> the discretion of the runtime/compiler.

When two independent nodes may panic, the compiler chooses which does so first.

### One chain per kind of effect in Guppy

Guppy has three base effects: output, allocation and random numbers. A node
joins each chain strongly (in sequence) or weakly (after the last strong node,
in parallel with other weak ones)
([source](https://github.com/quantinuum/guppylang/blob/d58fc8b755969bb5b9c19167e67a4786b5c53740/guppylang-internals/src/guppylang_internals/tys/__init__.py#L34-L84)):

| Effect | Chain | Strength |
| --- | --- | --- |
| Program output, early exit | output | strong |
| Trap | output | weak |
| Allocate a qubit | allocation | strong |
| Free a qubit | allocation | weak |
| Global random numbers | random | strong |

The cost of weak traps is stated: "[we ... do not guarantee the specific message
if there are multiple panics without intervening
results](https://github.com/quantinuum/guppylang/blob/d58fc8b755969bb5b9c19167e67a4786b5c53740/guppylang-internals/src/guppylang_internals/tys/__init__.py#L69-L74)".

Gates and reset have no effect. A destructive measurement only frees a qubit
([source](https://github.com/quantinuum/guppylang/blob/d58fc8b755969bb5b9c19167e67a4786b5c53740/guppylang/src/guppylang/std/quantum/__init__.py#L399-L418)).
**Inference:** measurements of unrelated qubits have no order between them, and
none against a trap.

### The other projects

- **Quake.** Gates, measurement and reset on wires have no memory effect: "[the
  operation introduces no effects on that
  operand](https://github.com/NVIDIA/cuda-quantum/blob/b6b6952e1bb290e173f1a401ec92406ed647d45a/cudaq/lib/Optimizer/Dialect/Quake/QuakeOps.cpp#L1687-L1726)".
  On references they read and write one shared resource. Mixing forms needs a
  patch: `null_wire`, `sink`, `borrow_wire` and `return_wire` carry false memory
  effects as a
  "[workaround to prevent MLIR from mistakenly reordering operations](https://github.com/NVIDIA/cuda-quantum/blob/b6b6952e1bb290e173f1a401ec92406ed647d45a/cudaq/include/cudaq/Optimizer/Dialect/Quake/QuakeOps.td#L808-L812)".
- **QCO.** `qco.measure` and `qco.reset` are `Pure`
  ([measure](https://github.com/munich-quantum-toolkit/core/blob/ce40dd6fe0061c949415e31a450f856943a74078/mlir/include/mqt/Dialect/QCO/IR/QCOOps.td#L114-L117),
  [reset](https://github.com/munich-quantum-toolkit/core/blob/ce40dd6fe0061c949415e31a450f856943a74078/mlir/include/mqt/Dialect/QCO/IR/QCOOps.td#L152-L153)).
  Its simulator draws every outcome from one generator as it walks the program
  ([source](https://github.com/munich-quantum-toolkit/core/blob/ce40dd6fe0061c949415e31a450f856943a74078/mlir/lib/Dialect/QCO/Utils/DDFunctionality.cpp#L2119-L2131)).
  **Inference:** a pass that swaps two independent measurements keeps the
  distribution but changes the seeded samples.
  MQT says of its QIR sampler that seeded results are "[repeatable within this
  sampling strategy, not across
  strategies](https://github.com/munich-quantum-toolkit/core/blob/ce40dd6fe0061c949415e31a450f856943a74078/mlir/include/mqt/Dialect/QIR/Execution/JIT/Session.h#L141-L142)".
- **Catalyst.** Gates, extract and insert are marked `NoMemoryEffect`
  ([gate](https://github.com/PennyLaneAI/catalyst/blob/83edb2b1266de653d19511262c1ca99833c96fbd/mlir/include/Quantum/IR/QuantumOps.td#L446)).
  `quantum.measure` declares no memory-effect trait
  ([source](https://github.com/PennyLaneAI/catalyst/blob/83edb2b1266de653d19511262c1ca99833c96fbd/mlir/include/Quantum/IR/QuantumOps.td#L1345)).
  **Inference:** MLIR then assumes unknown effects, so measurements keep their
  order.

I found no project that promises identical seeded samples after optimization.
Quest-rs needs that promise, so it must carry its own sampling order.

## 4. Promotion from reference form to value form

| | Method | At a run-time index | When it gives up |
| --- | --- | --- | --- |
| Quake `memtoreg` | Per qubit, over regions | Whole register stays in reference form | Silently; it counts the qubits left behind |
| MQT `qc-to-qco` | In source order, with a map of open slots | Puts all open slots back, then takes from the whole register | Compile error |
| Catalyst `convert-to-value-semantics` | Take before each use, put after | Whole register value is passed into the region or subroutine | Compile error |
| Guppy | None; places become values during compilation | Borrow and return | Not applicable |
| tket2 `BorrowSquashPass` | Removes return-borrow pairs afterwards | Acts as a barrier for that array | Leaves the pair |

**Quake.** "[a dynamic-index `quake.extract_ref`, or any view whose offset or
extent is not statically known, spans the whole
root](https://github.com/NVIDIA/cuda-quantum/blob/b6b6952e1bb290e173f1a401ec92406ed647d45a/cudaq/lib/Optimizer/Transforms/MemToReg.cpp#L337-L360)".
An operation it does not know "makes the output less optimized, never wrong".
The pass documents the drawback: leaving a qubit in memory "[is never wrong but
is also silent](https://github.com/NVIDIA/cuda-quantum/blob/b6b6952e1bb290e173f1a401ec92406ed647d45a/cudaq/include/cudaq/Optimizer/Transforms/Passes.td#L1586-L1591)".
Another pass handles one special case: a counted loop with a single access, by
the loop variable, to a register of fixed size. Any other loop is
"[left completely untouched](https://github.com/NVIDIA/cuda-quantum/blob/b6b6952e1bb290e173f1a401ec92406ed647d45a/cudaq/include/cudaq/Optimizer/Transforms/Passes.td#L1278-L1282)".

**MQT.** Constant slots become separate values. For a run-time index the
converter first restores them: "[Dynamic indices can alias any open slot. Flush
before extracting any operand of this
operation](https://github.com/munich-quantum-toolkit/core/blob/ce40dd6fe0061c949415e31a450f856943a74078/mlir/lib/Conversion/QCToQCO/QCToQCO.cpp#L844-L864)".
Control flow with basic-block successors is
"[unsupported](https://github.com/munich-quantum-toolkit/core/blob/ce40dd6fe0061c949415e31a450f856943a74078/mlir/include/mqt/Conversion/QCToQCO/QCToQCO.td#L15-L20)".

**Catalyst.** If a region uses a run-time index, it "[must take in the
reg](https://github.com/PennyLaneAI/catalyst/blob/83edb2b1266de653d19511262c1ca99833c96fbd/mlir/lib/QRef/Transforms/value_semantics_conversion.cpp#L909-L920)",
and constant slots of that register are then not passed separately.

**Undoing the cost.** MQT and Catalyst fold a put followed by a take when the
constants, or the SSA index values, are the same
([MQT](https://github.com/munich-quantum-toolkit/core/blob/ce40dd6fe0061c949415e31a450f856943a74078/mlir/lib/Dialect/QTensor/IR/Operations/Access.cpp#L55-L66),
[Catalyst](https://github.com/PennyLaneAI/catalyst/blob/83edb2b1266de653d19511262c1ca99833c96fbd/mlir/lib/Quantum/IR/QuantumOps.cpp#L130-L152)).
Both commute them only for unequal constants. tket2 requires "[identical constant
indices and ... a preceding
borrow](https://github.com/quantinuum/tket2/blob/9ff1a5b2bc2fba4ed9fe5888bce5f477e2ef144b/tket/tket-rs/src/passes/borrow_squash.rs#L17-L21)",
so that removing the pair cannot remove a trap. At an unknown index "[we can't
elide anything before this op with anything
after](https://github.com/quantinuum/tket2/blob/9ff1a5b2bc2fba4ed9fe5888bce5f477e2ef144b/tket/tket-rs/src/passes/borrow_squash.rs#L339-L346)".

## 5. Known failures

| Record | What went wrong |
| --- | --- |
| [Guppy 2122](https://github.com/quantinuum/guppylang/issues/2122), fixed by [2531](https://github.com/quantinuum/guppylang/pull/2531) in November 2026 | A take that may trap had no order against `exit`, so reordering could change "the success/failure status of the program". |
| [Guppy test](https://github.com/quantinuum/guppylang/blob/d58fc8b755969bb5b9c19167e67a4786b5c53740/tests/integration/test_array.py#L965-L986), expected to fail | Two takes of one element should trap, but "the borrow's are optimized away as effect-less". |
| [tket2 2154](https://github.com/quantinuum/tket2/issues/2154) | Removing a return-borrow pair also removed the order between two exits. |
| [Guppy 1669](https://github.com/quantinuum/guppylang/issues/1669), [1859](https://github.com/quantinuum/guppylang/pull/1859) | A static bounds check rejected a valid access inside a size guard. The check was disabled. |
| [Guppy 2652](https://github.com/quantinuum/guppylang/pull/2652) | `a[0] = qubit()` compiled, then trapped, because the old qubit was still in place. It is now a compile error. |
| [CUDA-Q 5814](https://github.com/NVIDIA/cuda-quantum/issues/5814), fixed by [5836](https://github.com/NVIDIA/cuda-quantum/pull/5836) after [5823](https://github.com/NVIDIA/cuda-quantum/pull/5823), which has a worked example, was closed unmerged | `memtoreg` kept a qubit as a wire while a run-time index still reached it through memory. The result was a missed gate or a verifier error. |
| [CUDA-Q source comment](https://github.com/NVIDIA/cuda-quantum/blob/b6b6952e1bb290e173f1a401ec92406ed647d45a/cudaq/lib/Optimizer/Transforms/MemToReg.cpp#L288-L296) | Two references to one qubit became two locations, "silently dropping the first gate". |
| [CUDA-Q 5927](https://github.com/NVIDIA/cuda-quantum/pull/5927), [5944](https://github.com/NVIDIA/cuda-quantum/issues/5944), [5953](https://github.com/NVIDIA/cuda-quantum/pull/5953) | The linear rule was tightened, broke nested `if` programs, and was relaxed again within two days. |
| [CUDA-Q 5795](https://github.com/NVIDIA/cuda-quantum/issues/5795) | An index near 2^61 wrapped to a low qubit instead of failing. |
| [MQT 1699](https://github.com/munich-quantum-toolkit/core/issues/1699) | A qubit was put back and also carried into a loop, so it was used twice. |
| [MQT 2892](https://github.com/munich-quantum-toolkit/core/pull/2892), [2904](https://github.com/munich-quantum-toolkit/core/pull/2904) | Taking one slot twice passed the verifier, "because each resulting SSA value still had one use". |
| [MQT 2889](https://github.com/munich-quantum-toolkit/core/pull/2889) | The converter accepted any two run-time indices as the same slot. |
| [MQT changelog](https://github.com/munich-quantum-toolkit/core/blob/ce40dd6fe0061c949415e31a450f856943a74078/CHANGELOG.md#L1183-L1184) | A design change, not a bug: "Stop inserting OpenQASM runtime assertions and require caller validation." |
| [Catalyst 2526](https://github.com/PennyLaneAI/catalyst/issues/2526), [2527](https://github.com/PennyLaneAI/catalyst/issues/2527) | Open qubits were not put back before a run-time index, so a gate that might touch wire 0 sat on "a completely independent data flow chain". |
| [Catalyst 2725](https://github.com/PennyLaneAI/catalyst/issues/2725) | Threading the register made unrelated qubits look dependent until constant indices were commuted. |
| [Catalyst 3353](https://github.com/PennyLaneAI/catalyst/issues/3353) | A pass assumed each register value has one use. The dialect does not require it, so the pass aborted. |

**Inference:** three patterns recur.

1. A use count on qubits does not protect the register. The taken state needs its
   own rule.
2. A take that may trap is an effect. Leaving it out of the order has caused
   wrong programs in Guppy and tket2.
3. Mixing reference and value form for one register is the main source of
   miscompilation.

## Comparison

| | HUGR and Guppy | Quake | QCO and QTensor | Catalyst |
| --- | --- | --- | --- | --- |
| Run-time take in value form | yes | no | yes | yes |
| Bounds at run time | trap at take | depends on the runtime | precondition | runtime error or growth |
| Clash at run time | trap at second take | depends on the simulator | precondition | assertion at calls; test in named gates |
| Clash at compile time | equal literals | equal constant qubits | equal constants or index computations | equal constants or SSA indices |
| Wrong slot on put | trap if occupied | no put | precondition; proven for QCO to QC | precondition |
| Register whole at boundaries | not required | not applicable | required | whole register passed if any index is run-time |
| Use check | per port | per result, unused allowed | per value, plus positions | none found |
| Order of traps | weak chain | none found | no traps | unknown-effect assertion |
| Order of measurement | by qubit only | by wire only | by qubit only | conservative |

"Not required" for HUGR means that the type does not record which elements are
out; I found no rule that an array must be whole at a call.

## Options for quest-rs

### What quest-rs does today

At commit [`18fcaaf`](https://github.com/eessmann/quest-rs/tree/18fcaaf1fc5f5acb864ca82a61377e07e3e51daf):

- The verifier rejects a clash only when the slot matches and every index is the
  same SSA value or the same constant
  ([source](https://github.com/eessmann/quest-rs/blob/18fcaaf1fc5f5acb864ca82a61377e07e3e51daf/crates/compiler/quest-language/src/ssa/verify/instruction.rs#L484-L488)).
- `execute_gate` resolves all operands, which tests bounds. It then tests
  distinctness for each broadcast lane just before that lane runs
  ([source](https://github.com/eessmann/quest-rs/blob/18fcaaf1fc5f5acb864ca82a61377e07e3e51daf/crates/compiler/quest-language/src/vm/dispatch.rs#L86-L151)).
  A clash in a later lane is therefore found after earlier lanes have run.
- "Dynamic indexing invalidates every tracked location on its storage root"
  ([source](https://github.com/eessmann/quest-rs/blob/18fcaaf1fc5f5acb864ca82a61377e07e3e51daf/crates/compiler/quest-language/src/ssa/quantum_flow.rs#L3-L7)).
  This is the same precision as Quake.
- A state-vector reset measures first
  ([source](https://github.com/eessmann/quest-rs/blob/18fcaaf1fc5f5acb864ca82a61377e07e3e51daf/crates/runtime/quest/src/execution/structured.rs#L682-L686)),
  so reset draws a sample too.

### The options

| Option | Model | For | Against |
| --- | --- | --- | --- |
| A. Take and put one element, with a run-time mask | HUGR | Proven in use. Elements can stay out across other accesses. | The verifier cannot see what is out. Put can trap. A mask is needed at run time. |
| B. Take and put without checks | QTensor | Simple and pure | Breaks the requirement to keep run-time bounds and alias checks. |
| C. Reference form for run-time indices, linear elsewhere | Quake | Small change from today | Two semantics in one module, and the failures in section 5. |
| D. Take a group, put a group | none; derived from A and B | One check per gate, as today. Put cannot trap or name a wrong slot. The verifier sees when a register is not whole. | Untested. An element cannot stay out across a boundary. |

### Recommendation: option D

All of this section is **inference**.

1. `take register, [i0, …, ik]` consumes a whole register. It returns the qubits
   and a *remainder*. It tests every bound, then that the indices differ, before
   any effect. It traps on failure.
2. A gate or call with run-time operands becomes take, operation, put.
   `put remainder, [q0, …, qk]` returns the whole register. The remainder records
   its indices, so `put` has no index operand and cannot trap.
3. The remainder has its own linear type. It may not be a block argument, a call
   argument or a return value. Registers are then whole at every boundary, and
   the type rule alone enforces it.
4. If all indices are constant, in range and distinct, `take` cannot trap.
   Promotion may then keep the elements as separate values, as MQT does, and
   must restore them before a run-time `take`.
5. A linear value is used exactly once, in the basic block that defines it. A
   branch must pass it once on each outgoing edge. It is never used through
   dominance. This is one pass over operands and edge arguments. It also avoids
   the case that Quake's rule had to be relaxed for.
6. A second check confirms that qubits carried by a loop or returned by a call
   keep their position, as QCO does. Use counts alone do not show this.
7. Order uses two tokens, as [issue 115](https://github.com/eessmann/quest-rs/issues/115)
   proposes. The **sampling** token passes through every measurement and
   state-vector reset, to keep seeded samples. The **order** token passes through
   outputs and every operation that may trap, including an unproven `take`.
   Unitary gates and proven takes use neither, if issue 109 allows a gate to
   cross a trap.
8. Keep traps in sequence at first. Guppy's weak order would let a different
   trap be reported, and today's error is deterministic.
9. A program that cannot be promoted is a compile error, as in MQT and Catalyst.
   A silent fallback would keep both forms alive.

A `put` followed by a `take` with the same index values may be removed. The first
`take` already passed the same test, so no trap is lost. The order token must
still connect its neighbours; tket2 2154 is the regression to copy as a test.

### What would make this wrong

- **Issue 109 keeps the exact gate prefix.** Then every gate needs the order
  token against every possible trap, and linear qubits free almost nothing near a
  run-time index.
- **Programs hold a run-time-selected qubit across a loop or call** that also
  uses the rest of its register. Option D must put it back and take it again each
  time. If this is common, option A fits better.
- **Most accesses stay run-time after constant folding.** The register value then
  forms one chain, with no more precision than `QuantumFlow` gives today. The
  prototype should measure this on real programs before the change is adopted.
- **Carrying values is expensive.** Rule 5 adds block arguments for every live
  qubit. If whole registers do not keep that number small, verification could
  cost more than today's.

### After the failed-run decision

[Issue 109](https://github.com/eessmann/quest-rs/issues/109#issuecomment-8076981543)
was settled while this note was being written. It removes the first risk above
and answers both questions this note raised:

- **Lane tests.** A group `take` may test every lane before the first one runs.
  Gates that ran before a failure are no longer promised or counted.
- **Which trap.** The first classical failure in program order is the one
  reported, so traps stay in sequence. This confirms rule 8.

It also changes rule 7. The order token now passes through measurements, resets
and every operation that may trap, not through outputs, which a failed run never
returns. **Inference:** that chain already fixes the order of samples, so one
token may be enough and a separate sampling token may be redundant.
