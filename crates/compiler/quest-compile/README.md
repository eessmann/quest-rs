# quest-compile

Canonical native-independent construction and compilation crate for the common QuEST program model.
It does not discover, link or initialize QuEST. `quest-language` owns semantic
values, finite quantum regions, structured SSA and verification; `quest-compile`
owns passes and compiled artifacts; `quest` owns native preparation and execution.

Text import, `circuit!`, `circuit_file!` and `ProgramBuilder` converge on:

```text
Program<Constructed> -> verify -> Program<Verified> -> compile -> Program<Executable>
```

The macro emits a checked template cached once per expansion. Each invocation
evaluates its Rust captures once in source order. `${Angle::pi(1,4)?}` preserves
an explicit exact target. `${0.25_f64}` and ordinary QASM `pi/4` remain floating
language values. There is no legacy macro or alternative executable lifecycle.

`ProgramBuilder` provides typed scalar expressions, inputs/outputs, arrays and
reference calls, gate definitions, modifiers, measurement/reset, control flow,
and matrix/channel/oracle payloads. `QuantumRegionBuilder` builds finite
capabilities for symbolic construction and compiler passes. Original bindings
are checked before `Program::from_region` or `ProgramBuilder::region` embeds
these capabilities in the common program.

Import `quest_compile::prelude::*` for finite compiler extension traits. Passes
retain full phase and signed controls and validate transformed publications.
They must preserve the first classical failure on each path and may neither
introduce nor remove a classical failure. Measurements and resets stay in
order relative to those failures so later seeded samples agree. Gates,
matrices, channels and barriers may cross a classical failure when other
dependencies allow. Resource limits and native failures may occur at
different points after optimization.

Each pass report exposes a read-only
`claim()` between two snapshots. A checked algebraic rewrite and an independent
replay give different guarantees. A numerical product can change rounding and
has no certified error bound. Earlier certificates remain scoped to their
original targets and replacements.

Bound parity and portable search replay the complete input binding, check
wire dependencies and require a live claim linking the ideal snapshots.
A changed result has fresh ideal and bound identities. Look up the original
ideal snapshot ID and parameter values on `ParityReport::source_binding()`
or `PortableSearchReport::source_binding()`. Historical claims cannot
authorize publication.

Portable search reports use `CostLabel::Exact(n)`, `UpperBound(n)` or
`Unknown` for each figure. `PortableScore::compare` returns `Ok(None)` when
the figures cannot establish an order. Search retains the incumbent in
that case. The [portable score guide](../../../docs/book/src/optimization.md#comparing-portable-scores)
explains register lanes, branch bounds and the two objectives.

The [optimization guide](../../../docs/book/src/optimization.md) covers migration,
automatic Native V2 fusion and global approximation requirements. Portable
`fuse` bounds product work separately. Terminal search charges a shared
`BudgetLedger` for live inputs, candidates and scratch. Inspect `usage()` for
cumulative work, peak bytes and current retained bytes.
Only the compiler publishes a `FusedRegion`. Call `bound.fuse(options)?` for
a terminal region and its report, or `bound.optimize_for(&target)?` for a
deployment-specific publication. A public `VerifiedFusionOrder` lets you
inspect the proposed schedule without authorizing its matrix values.

`export_source` retains original QASM syntax. `export_compiled` persists optimized
SSA, captures, exact targets, payloads and source evidence in a versioned digest
protected envelope. `load_compiled` applies caller limits and recreates checked
publications and dispatch recipes. Host-only payloads cannot silently become
QASM gate definitions.

Features: `macros` and `synthesis` (default), `codespan-reporting`, `serde`, and optional `workers`. Native `synthesis` calls `quest-synthesis` directly and never enables process workers. `workers` independently enables the optional process client.

## Saved programs and circuit templates

Compiled artifacts and the checked templates embedded by `circuit!` and
`circuit_file!` share storage version 7 for [linear SSA](../../../docs/book/src/ssa.md#linear-qubits).
Keep the source. Loading a different version reports the version found and
the version needed, and asks you to rebuild from source. For a saved
program, match
`ArtifactError::Incompatible { found, needed }`. A disagreement about
conventions such as target order or full phase gives
`ArtifactError::IncompatibleConventions` instead.

The artifact stores portable state, canonical decimal exact numbers and
historical `PortableClaimEntry` records. Target-fused regions, dispatch records
and `OptimizationTarget` stay out of the file. Each finite source
records its original owner and allocation ranges. Loading checks sparse
occurrences, provenance, bindings and certificate identities against those
ranges and independently recertifies each local rotation. History never
establishes a rewrite claim about the loaded executable.

Every merge that changes either stored layout must raise
[`STORAGE_VERSION`](../quest-language/src/semantic/mod.rs). Then replace the
[checked-in example](tests/fixtures/saved-program.json) from the workspace root.

```sh
QUEST_REGENERATE_SAVED_PROGRAM=1 cargo test --locked -p quest-compile --test saved_program
```

The test loads the example and compares its bytes with a fresh export.
It also checks the macro template's JSON fields against the version, syntax
and program in that same example. If the template fields change, update the
expected layout in the test when raising the version. Regeneration refuses
to replace changed bytes at the same version.

Finite region insertion uses checked semantic operations and SSA operand mapping. It preserves exact-angle captures, effects and original provenance without reconstructing gate syntax or adding placeholder scalar captures for oracle bodies.
See the [guide](../../../docs/book/src/index.md) and [interface table](../../../docs/book/src/interfaces.md).
