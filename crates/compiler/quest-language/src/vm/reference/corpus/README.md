# Pre-promotion interpreter corpus

Run `cargo nextest run --locked -p quest-language --all-features -E 'test(vm::reference::corpus)'`
from a workspace checkout. The tests read repository files at run time.
They retire alongside the interpreter in ADR 0033.

## Inventory

[The inventory](inventory.txt) counts source occurrences per file. Repeated
text in different tests counts each time. The four columns have separate meanings.

| Column | What the test does |
| --- | --- |
| Run | Admit 501 standalone sources and execute each one, including the expected failed runs. |
| Rej | Require 144 invalid inputs or incomplete snippets to fail at the declared stage. |
| Gen | Identify 25 literals from programs assembled by Rust. Exercise them in [generated.rs](generated.rs) and the [template limit tests](../../../semantic/stored/tests/limits.rs) and [stored declaration tests](../../../semantic/template/storage/tests.rs). |
| Cap | Check 45 [captured templates](numerical.md). Execute 35, reject two nonfinite scalar captures and one mismatched oracle width, and match seven compile-fail UI cases. |

[Discovery](discovery.rs) walks tests, examples and unit tests across the
workspace, the book and the native MPI consumer. It decodes Rust literals,
including the MPI consumer's five-qubit input. It reads `circuit!` bodies
as token streams, including generated source from the renamed-crate tests
and the native consumer's Rust format string. Both `quote!` inputs in the
macro adapter run here. One tests bit strings and comparison operators,
and the other supplies [two captures](numerical.md).

The scanner recognizes declaration and statement prefixes plus explicit
diagnostic fragments. Individual Rust documentation lines, the native
build tests' C and C++ functions, CMake and shell snippets, and the
`quest_sys` clone check are not OpenQASM inputs. Rust code that builds
programs needs its own fixture.

The book's includes resolve relative to the chapters. Anchors are checked,
and each enclosing file is visited once. In particular, the file macro tests
use `tests/fixtures/structured.qasm`, `docs/book/src/examples/bell.qasm` and the
Bell file emitted by each renamed-crate test. The interpreter also reads
`rotations.inc` from the renamed compiler test as a standalone declaration.
The macro test exercises its call, the nested standard library include and
the source location of a division by zero.

The resolver uses the pinned `stdgates.inc`, the nested `a.inc` and `b.inc`
from `qasm_includes.rs`, and the malformed `bad.inc` from `qasm_admission.rs`.
The syntax round-trip example's unavailable `library.inc`, malformed syntax
and hardware fragments fail during parsing. The [declaration tests](../../../semantic/declarations/tests.rs) replace
placeholder identifiers with Rust capture tokens. Plain source containing
those identifiers in a routine declaration must fail to parse.
The [stored template tests](../../../semantic/stored/tests.rs) also check
that a scalar placeholder without a declaration fails semantic admission.
The bound versions check lexical scalar order and transitive permissions.
[Both control signs and the adjoint](templates.rs) are checked separately
against the expected complex diagonal on every basis column.
Stored executions also compare both select arms on all eight inputs and
an entangled input, including the relative phase across the control.
The other rejections are listed
in [rejected.txt](rejected.txt), the compiler UI suite and `rejection` in
[mod.rs](mod.rs). The source tests still check missing or cyclic resolvers,
altered standard gates, foreign builder handles, malformed SSA, and explicit
parser, compile, frame and storage shortfalls. Valid source in such tests
also runs here under normal limits.

An inventory mismatch prints the observed rows. Check new source and generated
families, update their input and rejection cases, and review the changed counts.
A failed compilation, an unanticipated runtime error or a backend limit fails
the test.

## Constructed inputs

| Family | Coverage |
| --- | --- |
| Language tests | Short-circuit expressions, invalid powers, the four typed power fixtures before corruption, 150 branches and the long output name. |
| Compiler and runtime tests | An output name of 1 MiB, an OpenQASM array with 257 singleton dimensions, forecast barriers and reset, repeated optimization sequences, retained source padding, 16 individual T gates, the 100-iteration loops including 100,000 Hadamards, and four failing loop conversions. |
| Runtime architecture example | Every layer of the 4-, 8- and 12-qubit rings. |
| Verification example | Both 64-qubit declaration styles and indexed loops run using the same [generators](../../../../examples/verify_ssa/sources.rs) as the example. [Signed stabilizer columns](generated/wide.md) check the full state of the 5,000-gate H/CX circuit and the adjacent loops. |
| [Typed builders](built.rs) | Tutorial control flow, scoped locals, shared expressions, gates and adjoints, mixed procedures, mutable and ranked arrays, capture bindings and values retained after resource rejection. |
| Finite imports and numerical work | [Numerical cases](numerical.md) cover real scalar and oracle captures, imported regions, matrix and channel payloads, density matrices and channel rejection on state vectors. |

### Accounting for Rust construction sites

[The site inventory](sites.txt) records file, enclosing function, and the
sequence of construction calls in source order. The 181 functions with
builder or import calls contain 252 matches. The scanner also tracks
manually constructed captures and finite statements. These account for seven
more matches across six additional functions and one already counted.
Method calls require parentheses, so the scanner excludes `.region` field reads.

| Match | Occurrences |
| --- | ---: |
| `Builder` construction, including seven thread and two temporary directory builders | 87 |
| `ProgramBuilder` construction | 52 |
| `Program::from_region` and `Program::from_bound_region` | 55 and 29 |
| `.region()` and `.append_finite_fragment()` | 12 and 7 |
| `.into_executable()` and `.into_verified()` | 5 each |
| `ExpressionKind::Capture` and `StatementKind::Finite` | 4 and 3 |

After `=>`, each fixture ID names a family in [built.rs](built.rs),
[built/extra.rs](built/extra.rs) or [constructed](numerical/constructed).
A suffix such as `:2` requires the indicated number of fixtures across the
family. Repeated IDs reuse identical inputs. For example, several collective
tests prepare the same Bell program. The test checks the complete list of
187 functions and the counts of all 117 families, totalling 321 fixtures. A fixture
can execute multiple input rows. The captured Rx/Rz broadcast runs the
deterministic property generator and both signs of every generated angle.
[The export comparisons](export.rs) invoke the real checked writer, admit the
result with empty capture banks and compare every column against hand-derived
actions. Generated controlled calls share a phased rotation between a select
arm and a conjugation. Both direct and prepared execution retain the inactive
columns. The nested source case checks an arithmetic failure after measurement
and reset. The typed invocation is exercised directly because discovery finds
the public macro spelling.
The [builder export test](../../../../../quest-compile/src/builder/tests/export.rs) and typed macro invocation reuse the exact-quarter input.
The [artifact checks](../../../../../quest-compile/src/structured/artifact/checked/tests.rs)
use an exact Rz(π/2) rotation and both values of a Boolean input.
[Reload tests](../../../../../quest-compile/src/structured/artifact/checked/roundtrip.rs)
also cover a Hadamard, floating-point and rank-80 inputs, embedded synthesized
regions, and distinct matrix and channel allocations. The staged routine
imports exercise repeated calls and both signed controls around a select,
including all columns of the adjoint after loading.
The manually edited pair gate uses the 0.375 capture. The finite conditional
test exercises both reset polarities before and after a QASM round trip.

The following markers account for sites with no separate fixture.

| Marker | Disposition |
| --- | --- |
| `@missing-handlers`, `@power-limits` | [Dedicated comparisons](../tests.rs) exercise failures with backend or resource constraints. The [finite caller test](../../coherent/tests/finite.rs) runs a selected H on a gate-only backend despite an unrelated channel in main. A selected call that reaches a matrix must require a matrix handler before its first gate. |
| `!thread`, `!tempdir`, `!pattern` | Thread or temporary directory construction and syntax pattern matching. |
| `!loaded`, `!staged-source` | Loading an existing artifact or advancing a source checked elsewhere. The [stored builder tests](../../../semantic/stored/tests/structured.rs) check the last procedure result and the mutated row, then finite feedback, signed control, adjoint and a million repeats against independent expectations. The [restoration cases](../../../semantic/template/storage/tests/structured.rs) check array signatures, scalar isolation, unused channels and weakened handles. |
| `!foreign`, `!readonly`, `!alias`, `!invalid-procedure`, `!invalid-cast` | The builder tests require rejection of those handles, accesses, signatures or conversions. |
| `!invalid-payload`, `!invalid-fragment`, `!unresolved` | Rejected numerical binding, failed import or unresolved capture in an export test. |
| `!over-budget`, `!unfinished` | Rejected allocation or expression construction without finishing a program. |

The scope is the structured program supplied to the interpreter. Standalone
finite graphs used only for scoring, optimization or matrix construction
have no such import. Artifact corruption, native execution and collective
protocols remain covered by their own tests. Discovery checks tokens and
counts. When arguments, helper bodies or loop ranges change, review the
matching fixture as well. Run the corpus command above to check both
inventories. A mismatch prints the observed rows.

The [published measurements and execution counts](../../../../../../../docs/verification/2026-12-26-linear-ssa.md)
describe the original revisions. The larger inventory here postdates those
runs. Use [the aggregation command](orders.md#reproduction) for current
execution counts.

## Observations

[Inputs](inputs.rs) supplies typed scalars and arrays, both Boolean choices,
range and branch alternatives, normalized negative indices, aliases and
out-of-bounds cases. [Required scenarios](scenarios.txt) pin 63 IDs to
complete sources with whitespace removed. Each occurrence must exercise
the required number of rows before Boolean expansion. A missing ID, a
changed source or a dropped failure row fails the test. The three unbounded
loops must exhaust 128 steps.
The [selected target cases](../../../../../quest-compile/src/optimizer_contracts/target_execution/tests.rs)
include a shared procedure with a controlled phase at zero and 65 adjoint
repetitions. In `projected-bound`, the first zero-power call addresses
index 2 of a two-qubit register. Its bounds error precedes the alias in
the next call, even when the admission observer has stopped.
The [source contract tests](../tests.rs) also check the zero-power builtin
alias exception and the step at which a buffered barrier fails. The corpus
requires the exact barrier diagnostic on all three paths. An invalid
operand must still report a bound or alias failure first. An explicit
`end` in a value-returning function must fail at its call site if reached.
The nested case checks a measurement before that call and a reset after it.

[Call tests](runner/calls.rs) also compare physical requests on the three
original execution paths. The [nested broadcast](runner/nested_call.qasm)
checks the first arithmetic failure before any request from the call, even
at zero power and with the negative control inactive. Two seeds exercise
successful calls with different samples. The [repeated adjoint](runner/repeated_adjoint.qasm)
checks all 16 basis columns against hand-derived amplitudes. At 48 steps
the VM refuses the call before dispatch. At 49 it dispatches all 18 requests
and stops at the caller's terminator. At 50 it finishes. The [nested phases](runner/static_phase.qasm)
exercise both control polarities and two angle bindings on all 16 basis columns.
The [counted broadcast](runner/counted.qasm) covers positive, negative and
zero runtime powers of a gate call and a builtin. All 16 columns include
conditional phase. Invalid inputs check argument bounds before external
control bounds and require distinctness even at zero.

[The runner](runner.rs) starts the reference, direct and prepared paths
from identical states. It lowers the admitted syntax again for the reference
interpreter and checks the public verified program against that independent
execution. It also compares backend requirements with a fresh walk of the draft.
For ordinary vector inputs the runner uses seed 0 for every basis column
through three qubits and the zero column for larger cases. A second run on every nonempty
register uses seed 3 and a superposition of all zeros and all ones with
relative phase i. The million-qubit program uses these five starts on
wires 1 and 999,999, leaving all other wires at zero. Any request to operate
on a different wire fails the test. The interpreter still allocates and
checks the original register. The call frame limit is capped at the number
of regions because verified calls are acyclic.

Successful runs compare the full typed output including signed zeros and steps.
[The vector backend](vector.rs) accumulates columns densely through 16 qubits
and sparsely through 64. It allows up to 65,536 occupied entries and compares
the union of both amplitude supports with absolute tolerance `2e-12`.
Absent amplitudes are exactly zero. The two dense 64-qubit programs use
[exact signed columns](generated/wide.md) with the same direct and prepared
replay checks. Phase is never adjusted. Measurement and reset order,
outcomes and final SplitMix64 stream position are compared even on failure.
A failed run compares the typed first cause, source span, call context and
progress without reading the register. This checks interpreter equivalence
with a common test backend. Native kernels and QuEST's own random stream
remain the responsibility of the native execution tests.
