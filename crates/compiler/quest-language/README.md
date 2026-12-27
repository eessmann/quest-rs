# quest-language

Native-independent language contracts shared by the Rust token frontend, text
frontend, and circuit representation. The library builds independently of
`quest-compile`, procedural macros for circuits and native QuEST. The test
corpus uses `quest-compile` for real captures and finite imports. The library
requires no filesystem resolver or global diagnostic hook. Unsafe code is
forbidden and the workspace's strict Clippy policy applies.

Construct a channel with `KrausChannel::new(operators, tolerance, policy)`.
Its operators must have the same dimension and satisfy the completeness
check at the supplied tolerance. Keep the result in `QuantumPayload::Channel`
or a finite channel operation. Cloning a channel shares the checked operators.
Use `operators()` to borrow them and `tolerance()` to read the original limit.

`pauli::PauliString` puts the highest qubit first in text. For example, `ZX`
places Z on qubit 1 and X on qubit 0. Use `PauliString::from_pairs` to specify
only the non-identity positions in a wide string. The product returns a power
of i alongside the string, so X multiplied by Y gives `(1, Z)`.

`pauli::PauliSum` takes exact rational weights or converts finite binary64
weights exactly. It combines repeated strings and keeps every nonzero term,
including the identity. `PauliSumLimits` counts input terms before combining
them and bounds the numerator and denominator of each coefficient, including
intermediate arithmetic. Before converting or adding any weight, admission
checks every repeated string at a common denominator. It uses the largest
power of two and multiplies in the odd part of each distinct denominator,
allowing extra numerator bits for carries among terms of the same sign.
This conservative bound may reject sums that would fit after cancellation
or reduction. `first_noncommuting_pair()` returns the first pair
in canonical order that fails to commute. A Trotter formula specifies its own
term order.

`GateKind::lookup(name)` (from the crate root or `gates`) resolves built-in spellings. `GateKind::definition()`
provides canonical name, Rust adapter variant, parameter and target counts,
intrinsic controls, effect classification, adjoint parameter mapping, and an
exact decomposition. These definitions are emitted from one registry. Controls
are separate from targets; `ccx`, for example, has two controls and one target.
Decomposition sequences are in execution order and preserve global phase,
including when the gate is controlled. Gate parameters are unwrapped real
angles. `U(theta, phi, lambda)` follows OpenQASM 3.1:

```text
gphase((theta + phi + lambda) / 2);
rz(lambda); ry(theta); rz(phi);
```

`SourceSnapshot` owns immutable UTF-8 text and a display filename. Callers assign
`SourceId` identities within a compilation; filenames are not identities and a
new snapshot revision needs a fresh ID. `SourceMap` rejects identity reuse
without replacing an entry. Spans are half-open byte ranges checked against
snapshot length and character boundaries. Consumers revalidate serialized spans
against the owned snapshot; deserialization alone cannot establish text bounds.

`Diagnostic` (from the crate root or `diagnostic`) owns typed causes, stable `QL0001`–`QL0011` codes, stages, resource
quantities, sources, multiple labels, entity provenance, definition/call/include
traces, typed interpreter call frames, notes, and replacement suggestions. Specialist
gate-definition and diagnostic types live under `gates` and `diagnostic`
respectively; `matrix`, `payload`, `angle`, and `rational` are dedicated domain
modules without forwarding paths through `quantum`. An
occurrence remains available when a macro has compiler coordinates but no source
text snapshot; it becomes a validated label only when that snapshot exists.
Collections may be populated during construction; `validate_sources()` checks
every field backed by available source text. Diagnostic codes derive from causes
and cannot drift out of sync with them. Parser, semantic, and runtime errors expose
conversion helpers that preserve real resource quantities and use a typed generic
cause when an error has no structured expected/found fields.

`QuantumRegionBuilder` allocates finite qubit, bit, parameter, gate definition
and occurrence identities. Read each identity through `owner()` and `index()`.
Rewrites look up wires on their region and allocate replacement occurrences
through the edited `ProvenanceGraph`. Its `source_count()` and `next_occurrence()`
retain the original and extended ranges even after operations disappear.
`QuantumRegion::from_parts` requires the original number of parameters,
including any unused ones.

`BoundRegion::check_exact_rewrite` checks proposed instructions, history
and dependency reasons without publishing an executable. For fusion,
pass the ordered source occurrence IDs to `VerifiedFusionOrder::verify`.
The verifier checks each survivor against the original instruction and
replays the binary history of each product against its consecutive inputs.
External classical, sampling and explicit dependencies retain their own
reasons even when several connect the same two operations.
A verified order permits inspection only. It cannot certify matrix entries
or produce an executable. Use the fusion passes in `quest-compile` for that.

`OracleFragment::from_operations(qubits, operations, limits, tolerance, policy)`
admits an independent coherent body in the supplied order. Its wires must
share one owner and fit the local width. It checks operand shape, distinct
matrix storage and per-matrix unitarity. The body carries no source snapshot
or fusion claim.

With `serde`, deserialize a finite identity into
`quantum::evidence::RecordedId<T>`. Its `resolve(&builder)` method checks
the original owner and the allocated range before returning a live identity.
A signed control in historical evidence contains a recorded qubit.

Optional features:

- `serde`: serialization of diagnostic/source data and semantic gate identities;
  deserialization rejects reversed spans and duplicate source identities.
- `codespan-reporting`: `diagnostic::render_plain` returns text using owned snapshots, with
  labels, traces, notes, and suggestions. It never reads display filenames.

`semantic::admit(Module, CompileLimits)` performs scoped type and definite
assignment checks before constructing private `TypedModule` admission. The
structured syntax remains the export authority. `into_verified_parts()` moves
that syntax and independently verified executable SSA without cloning either.
The SSA has program-owned identities, scalar block arguments at joins and
loop backedges, memory state for classical storage, typed instructions and
explicit region calls. Edit `ssa::Program`, then call `verify(limits)`.
Only a checked `ssa::VerifiedProgram` can execute. The verifier checks
ownership, dominance, interfaces, aliases, effects, control flow and budgets.

A barrier inside a user-defined gate passes admission and verification.
When execution reaches it while buffering the gate, the interpreter checks
bounds and aliases, charges the barrier step and reports
`InvalidVerifiedProgram("barrier inside unitary gate")` at the barrier.
A top-level barrier still reaches the backend.
[Issue #191](https://github.com/eessmann/quest-rs/issues/191) tracks
support for executing buffered barriers.

Fixed arrays and bit registers support proven partial initialization; uncertain
indices require the relevant subtree to be initialized. Proven overlapping
mutable references are rejected statically, and unresolved dynamic overlap is
checked at execution. Quantum declarations are global. Their allocations hoist
to the entry block without making names visible before their declarations.
Named and indexed aliases are supported; unsupported alias forms are capability
errors in the selected simulator profile.

`semantic::builder` offers `Expr<T>` and `Local<T>` with sealed `Bool`, `Int<W>`,
`Uint<W>`, `Bit<W>`, `Angle<W>`, and `Float<W>` markers, plus distinct quantum
references. Constructors check widths and builder ownership. Arithmetic,
assignment, conditions, and registry gates construct the same syntax admitted
by the text frontend. Hygienic declaration names preserve handle identity across
nested scopes. `finish()` applies the shared semantic admission and budgets.

`TypedModule::retained_bytes()` and `VerifiedProgram::retained_bytes()` count
inline records, nested vector capacities, string capacities, and boxed syntax
with checked arithmetic. Allocator bookkeeping, externally owned source
snapshots, and host capture values are excluded explicitly and must be counted
by the owning planning boundary. Compilation checks syntax storage before
recursive lowering and verifier working storage before graph analyses.

In verified linear SSA, each gate consumes its qubits and produces their
next versions in operand order. Gates on disjoint qubits can be independent
even when both qubits belong to one register. Whole registers cross block
edges, including loop back edges. The order token sequences measurements,
resets and possible classical failures without adding to quantum depth.
Transformations must preserve overflow, division, conversion and bounds errors.
A checked take tests all bounds before checking that the selected qubits
differ, even for a zero power. See [linear qubits](../../../docs/book/src/ssa.md#linear-qubits)
for the register declaration recommendation and the low-level API changes.

`Interpreter::run` and `run_prepared` reject missing, extra or mistyped inputs
before checking execution limits or issuing backend requests. A failed run
leaves the backend state unspecified. The typed error retains its cause,
available source and call context, and the same `completed_measurements` and
`completed_resets` counts as a successful `RunOutput`. Each successful qubit
counts once, excluding any measurement internal to a reset. No outputs or
measurement results accompany a failure.

`ScalarType::can_implicitly_cast_to` distinguishes standard Boolean/integer/float
conversions from explicit Bit and Angle reinterpretations. Angle precision
changes and Float-to-Angle assignments are admitted; Bit copies require matching
widths. Registry and user gate parameters share real-value admission, with Angle
values interpreted as radians and Bit values requiring an explicit cast.

`quest_compile::classical::optimize(VerifiedProgram, OptimizationLimits)`
retains the input while optimizing a working copy. Its preflight reserves
three program sizes and per-node scratch. A no-op returns the original
verified snapshot. A monotone constant lattice follows
executable edges and merges scalar block arguments, including loop-carried
values. Successful scalar evaluations fold exactly; failed evaluations retain
their runtime instruction and source span. Constant branches simplify and
unreachable blocks are removed. Common scalar expressions are reused within
blocks only after the first evaluation, preserving its potential trap. Dead
computation removal is limited to proven nontrapping instructions; memory and
quantum effects remain ordered. Floating constant identity includes the sign of
zero, and no approximate numeric identities are applied. Work, iteration, and
storage budgets bound optimization. Every returned program passes independent
verification; failure exposes no partially transformed candidate. The outer
program wrapper retains frozen export syntax, source snapshots, and host captures.

Oracle capture declarations in the Rust token profile carry only a local
`OracleId` and a fixed qubit signature. Calls remain ordinary SSA `Call`
occurrences targeting an oracle region. Captured payloads belong to the circuit
binding layer. The interpreter emits `OracleRequest` values with ordered targets,
signed controls and an explicit adjoint bit; backends without oracle support
return a structured capability failure. Numerical `adjoint @` is distinct from
exact `inv @` and negative powers.
