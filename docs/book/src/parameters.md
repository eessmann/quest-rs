# Parameters, captures, and subroutines

## Captures are evaluated once

A `${ ... }` expression captures a Rust `f64` or an explicit exact `Angle` when `circuit!` constructs the program. It is evaluated once per lexical capture, even if its gate occurs in a runtime loop or a called region. `f64` captures remain finite floating values. `${Angle::pi(1,4)?}` retains the exact mathematical target alongside its native floating realization; QASM `pi/4` retains ordinary floating language semantics. A capture is not a callback into Rust during interpretation.

```rust
{{#include ../../../crates/runtime/quest/examples/tutorials.rs:captures_once}}
```

This test expects one push into the Rust vector and four quantum-loop iterations. The range `[0:3]` includes both endpoints. A `for` loop's range expressions are evaluated on entry; a `while` condition is evaluated on every iteration.

OpenQASM `input` declarations instead name classical values supplied through `RunInputs` for each execution. `output` declarations become named entries in `RunOutput`. These values have language types and are checked at the runtime boundary. Neither mechanism changes the program's quantum register interface.

## `gate` versus `def`

A `gate` definition has real-valued gate parameters and quantum operands. Its body must remain unitary: calls to other admitted gates and global phase are supported; measurement, reset, classical side effects, or an effectful subroutine do not become valid because they are hidden inside a definition. Definitions can be referenced before their source declaration. Recursive call graphs are rejected.

A `def` subroutine has typed classical and quantum arguments, may return a
typed classical value, and may perform effects permitted by its interface.
Qubits are allocated only at global module scope. Quantum arguments refer
to those existing qubits.

A function with a declared result must supply a matching value at each
`return`. A reachable path that falls through the closing brace is a
compile error. An explicit `end` exits the current invocation without
a value. In a void procedure the caller resumes. In a function with a
declared result, taking that path fails at the call site with
`InvalidVerifiedProgram("instruction result count changed after verification")`.
Other paths can still return a value normally.

## Arrays and references

A `ClassicalValue` in `RunInputs` or `RunOutput` can hold a scalar or a nested
array. Use `as_array()` to borrow the elements. Use `into_array()` to take
the vector or recover the original scalar in `Err`.
A by-value `ClassicalValue::Array(values)` pattern can no longer move
out the vector because `ClassicalValue` implements `Drop` to release deep
arrays without exhausting the call stack.

Mutable arrays are passed as references, so a subroutine can update the caller's storage. A readonly formal grants observation without mutation. The checker tracks initialization and rejects proven overlapping mutable references; unresolved dynamic overlap is checked against actual indices at execution.

```rust
{{#include ../../../crates/runtime/quest/examples/tutorials.rs:array_arguments}}
```

Reading an uninitialized scalar or array element is invalid. Assignment to a statically known element records that element's initialization; uncertain dynamic writes do not prove every element initialized. Aliases created with `let` retain the original storage identity and mutability. Unsupported range/concatenation reference forms are capability errors rather than a different interpretation of the source.
