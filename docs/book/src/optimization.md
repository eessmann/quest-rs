# Optimization and certificates

## Reading a pass report

Use `report.claim()` on a pass report, `outcome.claim()` after
`PortableOptimizer::search` / `.optimize_portable()`, or `target.claim()` after
`TargetOptimizer::optimize` / `.optimize_for(&target)`. The read-only
`ScopedClaim` connects `input()` to `output()`. Compare those identifiers with
the executable snapshots you passed in and received. Its `kind()` describes the
weakest guarantee established across the selected changes.

Portable passes (`Staged<T>`, `RegionPipeline`, `StructuredPipeline`,
`PortableOptimizer`) are strictly deployment-free and never emit
`PassClaim::NumericalRounding` (enforced by `PortableClaimKind`). Target
publications (`TargetRegion`, `TargetProgram`, and opt-in `FusedRegion`) are
pure-Rust and strictly terminal: they cannot re-enter portable passes, convert
back to `BoundRegion`/`Program<Executable>`, or export a compiled artifact. Pass any of
the four finalized publications (`Program<Executable>`, `TargetProgram`,
`TargetRegion`, or `FusedRegion`) directly to `Environment::prepare` or
`CollectiveEnvironment::prepare_coherent`.

| `PassClaim` | What you can rely on |
| --- | --- |
| `Unchanged` | The executable identity is the same at both ends. |
| `ExactAlgebra` | Checked algebraic rules preserve the ideal action. |
| `ExactReplayed` | An independent replay verified ideal equivalence. |
| `LocalCertified` | Each certificate covers its own target and replacement. |
| `GlobalCertified` | The operator error contributions compose across this whole program. |
| `NumericalRounding` | The selected program includes a binary64 product. Its rounding can change and there is no certified error bound. |

For example, if a pass cancels two Hadamards and the next pass fuses two
remaining gates, the published result carries `NumericalRounding`.
If the product loses the cost comparison, that trial leaves the earlier
claim intact. An exact identity concerns the ideal operation. Floating
execution can still differ bit by bit. Structural validation, a lower score
and a small measured residual each answer separate questions.

`outcome.search_report()` gives the optional `BeamReport`.
`selected_steps()` lists the claims for selected changes in order. With
`workers`, use `certificate_for(step)` to inspect the exact, rotation or
approximation evidence for that step. `cumulative_error()` adds selected
local allowances and can survive a later fusion. Only `GlobalCertified`
supports a whole-program error bound from `operator_error_bound()`.

### Comparing portable scores

Read `outcome.report().before_score()` and `after_score()` after portable
search. Each figure in `PortableScore` carries a `CostLabel` of `Exact(n)`,
`UpperBound(n)` or `Unknown`. Finite regions have exact counts. Structured
programs count each broadcast lane, measurement and reset separately.
A barrier or payload acts once on all its wires. For example, `t q;` on
a 16-qubit register contributes 16 operations in one T layer. Sharing a
scalar control across the lanes makes them depend on one another.
Sampling order alone adds no depth. Measurements into the same bit depend
on each other even when the qubits differ. Writing separate bits of a
register lets independent measurements share a layer.

An unchanged whole-program import uses its finite dependency graph, including
explicit dependencies between disjoint gates. An embedded or rewritten
import may retain a dependency without a way to match its endpoints to the
current instructions. In that case both depths are unknown. Loaded finite
histories also leave depths unknown because they omit the dependency graph.

For a branch the compiler bounds each count by the larger arm and leaves
depths unknown. Dynamic indices and unresolved measurement feedback can
also leave depths unknown while operation counts stay exact. Reachable
calls, powers and loops give unknown scores until the compiler can
account for the entire execution.

`ExactReduction` compares operations and then dependency depth. The named
fields of `PortableScore::CliffordT` compare in order of T-count, T-depth,
multi-qubit gate count, dependency depth and total operations. Only an
exact tie moves the comparison to the next figure. For example, an upper
bound of three beats an exact four, while an upper bound of four leaves
the comparison inconclusive. Search replaces the incumbent only when
`candidate.compare(incumbent)?` gives `Some(Ordering::Less)`. A result of
`None` retains the incumbent and its claim. Comparing different objectives
returns an error.

### Admission during portable search

Both objectives charge the input and its first score to the request ledger.
If either fails, search returns an error. Later proposals reserve storage
before copying the incumbent and charge generation, verification and scoring
even if the comparison is inconclusive. A loop with an unknown score still
costs work for every instruction in its body. The structured passes reserve
their configured working storage (64 MiB by default) alongside the live
programs. Bound search also holds the ideal result while it binds and
checks the new executable against the original.

When an optional proposal reaches the shared work or storage limit, inspect
`outcome.stop_reason()` for `WorkLimit` or `StorageLimit`. The outcome keeps
the last admitted program, score and claim. Its `budget()` includes work
spent on discarded proposals. Their temporary storage contributes to
`peak_bytes` and is released before publication.

After `staged.apply(PortableBeamPass(options, beam), &ledger)`, read the
same reason from `report.stop_reason()`. The report covers only that pass.
The stage keeps earlier claims and adds each error contribution once.
If the required rollback copy cannot fit, `apply` returns a `StageError`
with the untouched input before cloning it.

### Migrating a caller

Keep the consuming calls and tuple returns. Replace `evidence()`,
`rounding()`, `rounding_changed()` and `numerical_rounding_changed` with a
match on `claim().kind()`. The former `OptimizationEvidence` and
`RoundingStatus` enums are replaced by `PassClaim`. Read `claim().input()`
and `claim().output()` in place of the old `input_snapshot` and
`output_snapshot` fields or accessors. Read synthesis bounds through
`operator_error_bound()`, which returns `Option<&RBig>`. Add
`max_matrix_work` to explicit `FusionOptions` literals or use
`..FusionOptions::default()`. Handle overflow from
`RetainedStorage::matrix` with `?`. A request ledger can return
`Error::WorkLimit` and `Error::StorageLimit` on mandatory admission.

A symbolic pass names `OptimizerSnapshot::Region`, a bound pass names
`Bound`, and verified SSA uses `Structured`. Two bindings of one ideal
region share its `source_snapshot_id()` and have distinct executable
`snapshot_id()` values. An exact rewrite that changes a bound region
gets both a new ideal source and a new executable identity. Read the
input's ideal snapshot ID and parameter values from
`PortableSearchReport::source_binding()` or `ParityReport::source_binding()`.
Both return `None` for an unchanged result or an unbound pass. The report
retains the binding while any clone survives.

Use `BoundRegion::check_exact_rewrite` to validate proposed instructions,
dependencies and history. This returns `()` on success. The compiler
replays the binding and checks the live claim linking the two ideal
snapshots before it publishes the independently bound replacement.
`QuantumRegion::from_parts` requires the entire parameter list, including
parameters unused by the surviving gates.

Pass the ordered source occurrence IDs as the second argument to
`VerifiedFusionOrder::verify`. Each ID occurs exactly once. A survivor
keeps its instruction, including its operands and angle targets. A
numerical product needs a binary history of consecutive factors even
when it reuses the first ID. Every external dependency retains its
reason after contraction. Sampling edges preserve replay order and
cannot stand in for physical dependencies.

A verified order lets you inspect a proposed schedule. For example, both
I and −I have the right shape and history for a contraction of X followed
by X, yet −I reverses every amplitude. Only the compiler constructs and
publishes executable products. Replace `bound.into_fused(order)` with
`bound.fuse(options)?` to get a `quest_compile::FusedRegion` and its
report. Use `bound.optimize_for(&target)?` for target optimization.

To build a standalone oracle, replace `OracleFragment::from_fused` with
`OracleFragment::from_operations(qubits, operations, limits, tolerance, policy)`.
The operation list is checked afresh for coherent operations, wire ownership
and range, storage limits and numerical unitarity. The resulting oracle
carries no source identity or fusion claim.

### Choosing an approximation policy

The Native V2 optimizer can apply terminal fusion under
`ApproximationMode::Disabled` and `ApproximationMode::local(epsilon)?`.
Disabling certified approximation leaves ordinary floating-point
optimization enabled. To require composable error bounds, use
`ApproximationMode::global(epsilon)?`. It excludes numerical fusion and
admits only supported finite circuits. At admission, `TargetOptimizer` rejects structured
global requests and finite requests containing numerical payloads,
oracles, conditionals, measurements, resets or channels. An explicit
synthesis call can still supply local certificates. Clifford+T search
also excludes automatic numerical fusion. Direct calls to `BoundRegion::fuse`
and `TargetRegion` optimization remain explicit requests for numerical treatment.

## Classical structured optimization

The consuming `optimize_classical` wrapper preserves source snapshots, frozen structured syntax, and once-evaluated captures. Constant propagation, pure common-expression elimination, branch simplification, and dead pure computation are bounded and the resulting SSA is independently verified.

```rust
{{#include ../../../crates/compiler/quest-compile/tests/tutorials.rs:classical_optimization}}
```

Constants flow across joins only when incoming values justify the same result; loops use a bounded fixed-point analysis. A potentially trapping operation is retained unless its successful evaluation is proved. Quantum operations, memory effects, and stochastic events cannot be removed as dead scalar work.

The exported syntax in this tutorial still contains `else`, although the executable branch was simplified. This is intentional: `export_source` preserves the original syntax, while `export_compiled` preserves the optimized executable.

## Structured quantum windows

The explicit `optimize_quantum` pass keeps gate motion within individual SSA
blocks. It traces linear qubits to static register positions, cancels exact inverse
pairs across proven commuting operations, and resynthesizes CNOT/Clifford+T affine
parity windows.

```rust
{{#include ../../../crates/compiler/quest-compile/tests/tutorials.rs:structured_quantum_optimization}}
```

Mutable scalar qubit parameters can participate in a window. Calls, effects,
barriers, dynamic operands, broadcasts and power modifiers end it. Across an
exclusive acyclic chain of jumps, the pass can delete a pair of inverse gates
at the two endpoints. Each deletion stays in its original block.

Identical floating parameter bits may justify structural cancellation against
an explicit inverse. They never become ideal rational-π angles or permit
floating angle merging. The pass preserves syntax, captures and sources,
records input/output occurrence provenance, and
independently verifies all SSA after transformation. `StructuredQuantumOptions`
separates work, storage, compile and linear-synthesis limits.

A structured rewrite identifies each input occurrence by block, instruction
index and optional source span. Read its outputs as
[linear IDs](ssa.md#working-with-the-low-level-api) grouped by emitted
operation. For each operation, read all its results in the report's
`(SlotId, index)` interface order, or operand order when no interface is
given. For example, a rotation certificate lists the target first, then
its controls. A two-qubit gate contributes two results. Deletions have none.

`Program<Executable>::optimize_for(&target)` (and `TargetOptimizer::from_executable`)
tries numerical fusion in static windows under the chosen target policy,
returning a strictly terminal `TargetProgram`. The compiler validates each
resulting oracle fragment before publishing the new SSA and capture bank
together, comparing the original and an exact cleanup candidate under the same
terminal policy. The candidate must improve at least one comparable block
without worsening another. Check the outer report for the selected claim and
`skipped_stages()` for any declined stages. An intermediate report applies only
to its own snapshots.

## Exact region transformations and fusion

`QuantumRegionBuilder` retains exact rational angles and symbolic parameters until binding. Finite passes are compiler extension traits imported through `quest_compile::prelude::*`. Bind original obligations and import the result into `Program<Constructed>` for execution. `ProgramBuilder` can embed the same finite capability beside classical computation. Compilation passes are explicit; construction does not run an optimization pipeline.

```rust
{{#include ../../../crates/compiler/quest-compile/tests/tutorials.rs:ideal_optimization}}
```

Exact local rewrites cancel inverse operations and merge compatible exact rotations across dependencies only when the movement is justified. Global phase and signed controls remain part of the operation. Arbitrary floating angles do not gain exact identities because two decimals look opposite.

CNOT synthesis acts on a bounded linear reversible map over GF(2). Gaussian and PMH candidates use the same ordered wire interface; selection does not change the basis permutation. The exact affine parity pass tracks X offsets and parity-dependent phases, combines equal parities, and retains scalar phase. A coherent control turns a scalar into relative phase, so discarding it would invalidate the transformation.

After binding, `BoundRegion::fuse` can combine adjacent gates and supplied matrices,
including general operators and controlled scalars, returning a strictly terminal
`FusedRegion`. Target optimization (`BoundRegion::optimize_for(&target)` /
`TargetOptimizer::from_bound`) can first commute gates. A supplied matrix keeps its
schedule position. Both paths keep explicit global phases separate.
Effects and conditional instructions end a product.

If the circuit applies A then B, the fused matrix is `B * A`. The first
target supplies the least significant local bit. Identical ordered signed
controls stay external. Differing controls are embedded into the matrix
so each factor acts as the identity in its own inactive sectors.
The verifier checks target order by first appearance. When a later
factor changes the controls, the shared controls follow the targets
already accumulated. Then each new factor contributes its targets and
controls in order, skipping wires already included.
All wires count towards the width limit. A single target with four shared controls therefore needs a limit
of at least five, even for a two-by-two product.

The compiler checks that ordered factors cover the input occurrences
exactly once. An explicit dependency can collapse inside one product
only when the checked order respects it. External edges retain their
reasons. The compiler rebuilds wire dependencies, checks for cycles and
validates the result before publication.

Sequential faer multiplication can introduce cancellation or underflow
even when every entry stays finite. A nonfinite product is skipped.
The new matrix carries no inherited unitarity evidence. If your next
step requires it, check the product with `check_unitary` at your chosen
tolerance. A successful numerical check leaves the pass claim unchanged.

## Sizing fusion and search

Count matrix **storage** by live allocation. A cloned matrix used twice
retains one padded payload. Two independent matrices with equal entries
retain two. This also applies inside channels, conditionals and oracle
bodies. Every reference still incurs operand costs and every application
still contributes execution work. Use `region.matrix_bytes()` for the
distinct payload in one region. For several regions, pass one
`quest_compile::language::quantum::RetainedStorage` to
`retained_bytes_with` on each and read `matrix_bytes()` on that walk.
Drop the walk to release its references.

The portable pass accepts the following `FusionOptions` limits.

| Limit | Default | What it covers |
| --- | ---: | --- |
| `max_qubits` | 4 | Targets and controls in one product |
| `max_fused_operations` | 32 | Factors in a block |
| `max_matrix_bytes` | 1 MiB | All new products and temporary matrices live together in one order |
| `max_matrix_work` | 10,000,000 | Sum of 16 × d³ for attempted products of dense dimension d |
| `max_provenance_bytes` | 64 MiB | Edited history, report, ordering witness and verification scratch |
| `max_provenance_work` | 4,000,000 | Setup, scoring, history and verification work |

The source's `ProgramLimits::max_matrix_bytes` also includes the input
allocations. Keep room for an earlier product while its replacement and
temporary buffers coexist. For example, two references to the same
128-byte two-by-two matrix can share one input. With identical operands,
their product needs another 128 bytes and 128 matrix-work units. The
program peak is 256 bytes even though the result retains only 128.

Read `matrix_work` and `work` separately on the portable report.
`peak_matrix_bytes` includes the inputs and `matrix_bytes` counts the
returned program. `fusion_status` is `None` for an exact pass.
`FusionStatus::MatrixBytes` can skip a pair and leave room for smaller
ones. `MatrixWork`, `ProvenanceWork` and `ProvenanceBytes` stop further
proposals. Ideal and compiled regions allow 4096 metadata bytes per
configured operation, pooled across the region. Compiled metadata
includes source labels, bindings and dependencies. If final admission
fails, `ProgramBytes` identifies the rejected publication. The original
snapshot and history remain available and attempted work stays charged.
Invalid inputs or insufficient space for mandatory checks produce errors.
Optional exhaustion preserves the last fully admitted publication.

### Terminal search and the shared budget

`TerminalOptions` defaults to a window of 64 instructions, four wires,
32 factors, 1 MiB of new matrix storage and 64 MiB for provenance.
`TerminalReport::matrix_work()` includes rejected products across orders.
`peak_matrix_bytes()` reports the largest single-order matrix peak.
`fusion_status()` records configured limits even if `status()` says
`TerminalStatus::Complete`. Only a strict, comparable improvement on the
same deployment replaces the incumbent. A tie keeps it.

`StructuredTerminalReport::fusion_status()` records the first limit
reached across attempted windows. `BeamReport::fusion_status()` reports
the selected terminal treatment, including when it keeps the input.
Both return `None` if no terminal fusion ran. For example, a 383-byte
matrix allowance skips an H and X product that requires 384 bytes.
The search can complete with `Some(FusionStatus::MatrixBytes)`.

Use `OptimizationLimits` for the whole request. The default ceilings
are 10,000,000 work units and 256 MiB. This ledger covers the original,
current best and challenger while they coexist, including live matrix
allocations, metadata, proofs, reports, scoring and verification scratch.
Historical evidence sizes are cached when records are added. A finite
graph edit copies the immutable handles. Structured admission includes
source, capture and location visits and reserves one work unit per
encoded byte of historical evidence and input specializations.
Product work counts towards the request limit. Rejecting a proposal releases its
temporary storage and leaves spent work charged. On optional
`WorkLimit` or `StorageLimit`, inspect the last fully admitted result.
`Unscorable` signals a comparison that could not justify a change.
Read `TerminalReport::status()` or `OptimizationOutcome::stop_reason()`
separately from the mathematical claim.

For bounded beam scheduling — local-first expansion, rotating worker sweeps
under one shared request cap, pre-admitted request traces, and fallback rules —
see [ADR 0023](https://github.com/eessmann/quest-rs/blob/main/docs/adr/0023-schedule-bounded-beam-search-and-organize-crate-domains.md)
and the [domain import migration guide](https://github.com/eessmann/quest-rs/blob/main/docs/domain-import-migration.md).

`outcome.budget()` records `work`, `peak_bytes` and `retained_bytes`
at optimizer publication. To follow live usage, clone `optimizer.ledger()`
before search and inspect `usage()` while the outcome lives and after
dropping it. For direct terminal calls, inspect the ledger you supplied.
A retained opaque communication trace can outlive the report. The
compiler uses conservative reservations. Process RSS, caller-owned
programs extracted by `into_input` or `into_program`, and native
preparation have separate lifetimes and costs.

## Choosing what to count

Use `region.logical_estimate(SimulatorProfile::StateVector)` to inspect a
bound region before selecting a backend. Each top-level instruction except
a barrier counts once, including an identity, an oracle or a conditional.
Shared matrix bytes count at every use. The density profile estimates two
passes per operation. The portable `fuse` pass keeps its heuristic and
records both estimates in `report.logical` as `LogicalChange { before, after }`.

For a particular register, build an `OptimizationTarget` from
`register.deployment().compiler_snapshot()?` and a cost profile. Use
`OptimizationTarget::once` for one execution, or `new` with a positive
exact rational expectation. The forecast checks the plan's width and uses
the same budget ledger as other work in its request. This excerpt from the
`optimize` example inspects the chosen bound region under a fresh reporting
budget.

```rust
{{#include ../../../crates/runtime/quest/examples/optimize.rs:forecast}}
```

### Native V2

`CostProfile::NativeV2(NativeWeights::default())` uses QuEST recipes. An
identity issues zero calls. A U gate issues four, or ten with one negative
control. Each is one logical operation. The score uses relative work units.
With the default weights its known components are

```text
preparation = prepared_matrix_bytes / 1024
per_run     = dispatches + sides × (2 × state_passes + arithmetic)
              + coordination_steps + known_communication_bytes / local_state_bytes
total       = preparation + expected_executions × per_run
```

All six weights are configurable positive integers. A pass counts a read
and a write. The other five weights default to one. State vectors have
one side and density matrices have two. The recipe already counts actual
API calls, including any second matrix call. Only passes and arithmetic
get the side multiplier. A local state holds 16 bytes per complex amplitude.

Prepared payload counts each physical forward and adjoint pair once. A
validated non-diagonal unitary can share a pair across signed profiles
when its retained storage and numerical evidence match. General, diagonal
and scalar operators embed the controls and need a pair per ordered profile.
Every occurrence contributes execution work. A diagonal matrix costs one
arithmetic unit per side. Dense work uses the dimension actually
dispatched. For example, a two-by-two unitary with three native controls
retains dimension two. Embedding those controls into a general matrix raises
the dimension to sixteen. Use `with_overhead` for known extra coordination
and communication per run. All divisions and expected counts stay rational.

### Clifford+T V2

`CostProfile::CliffordTV2` compares the following quantities in order.
A smaller value at the first difference wins.

1. Explicit T and T† gates, including controlled occurrences.
2. T-depth, the largest number of those gates on one dependency path.
3. Gates with at least two wires, counting controls.
4. Longest dependency path counting every instruction.
5. Total instructions, including barriers and effects.

Both depths follow wire, classical and explicit dependencies. Sampling order
alone adds no depth. For example, measuring 16 disjoint qubits into separate
bits takes one layer. Replay still samples in order for a given seed.

This is a structural objective for one circuit. An oracle counts as one
instruction. Arbitrary rotations receive no assumed T synthesis cost.
Structured search compares changed blocks separately, preserving static
barriers and declining comparisons when an effect would hide dependencies.
It skips numerical fusion for this profile.

### Comparing forecasts

Use `target.compare` to check deployments, profiles and weights. Both
objectives keep the incumbent on a tie or when opaque MPI traffic differs.
Only identical ordered traces on the same deployment cancel. The trace
retains signed controls, wire order, angle bits, matrix dispatch mode and
nested oracle boundaries and adjoints. It ignores identities, barriers
and occurrence identifiers. Known overhead never removes an unknown
component. A lower known total alone cannot justify publication.

For speed claims measure the prepared programs on the intended deployment.
The compiler and runtime Criterion cases separate forecasting, exact
scoring and execution. Timings never enter candidate selection.

## Certified generation boundaries

The default `synthesis` feature exposes `NativeSynthesis`, a portable in-process Rust Ross–Selinger generator. Pass it explicitly to `synthesize_rotations`; ordinary simulation uses native arbitrary-angle gates. Its policy bounds work, precision and storage and supports cancellation. The optional `workers` feature adds process clients and QuiZX integration. Every generator candidate is independently checked against the requested target, interface and error budget; cancellation, exhausted work, unresolved precision and certificate rejection remain distinct failures.

```rust
{{#include ../../../crates/runtime/quest/examples/tutorials.rs:certified_synthesis}}
```

This tutorial synthesizes a Z rotation from an exact dyadic representation of the requested floating angle. The rotation backend is a candidate generator; the parent checks the approximation against the declared target and budget. A per-rotation bound is local. A whole-circuit bound needs an explicit composition argument and must not be inferred by displaying the same epsilon beside every rotation.

The QuiZX adapter uses bounded Clifford+T regions with at most four qubits and 128 input gates. It neither adds ancillas nor changes the interface. Extraction can ignore global scalar phase, so the parent recovers and verifies an exact eighth-root scalar against the original full operator. Phase-insensitive equality is insufficient. Unsupported signed controls or gates produce capability errors instead of an approximate translation.

Certificates retain both the target and the accepted candidate. Reports distinguish exact replacements, local approximation evidence, numerical rounding changes, and resource failures. Source provenance and research references are documented in the repository's `docs/openqasm-provenance.md`.


## Synthesis on structured SSA

`Program<Verified>::synthesize_rotations` replaces bound
`rx`, `ry` and `rz` operations on static, nonaliased scalar operands. Run
`optimize_classical` first to expose evaluated parameter expressions; once-evaluated
Rust captures are also available to the compiler analysis. Runtime input angles
and dynamic targets fail an explicit synthesis request with the original
occurrence attached. A mutable scalar qubit parameter can be a static wire
inside a gate definition.

```rust
{{#include ../../../crates/runtime/quest/examples/tutorials.rs:structured_certified_loop}}
```

Every accepted replacement has a project-owned controlled certificate, its ordered
static wires, seed, source occurrence and fresh linear result IDs. An additional
exact check proves the adapter from certified gates into SSA, including every scalar
`W` factor. The complete replacement program passes independent SSA verification.
Original source, definitions and captures remain available through source export. Compiled export retains the accepted SSA and serialized certificate evidence, including the generator identity, seed, target, candidate, limits and publication identities. Loading independently rechecks these rotation certificates.

The example captures each Rust expression once, replaces one static rotation
occurrence, and proves that the occurrence executes twice. Before transformation,
a bounded classical interpreter traces the original verified SSA with its actual
captures. Quantum gates only increment the rotation count; measurement and reset
abort this analysis. A completed trace therefore proves a count for every quantum
input, including finite loops and powered calls. This is a deterministic control
flow proof, not sampling of quantum states. Analysis uses at most one million
interpreter steps, 64 call frames and 64 MiB of storage.

If that trace cannot complete, the report instead composes sequential costs and
takes the maximum across exclusive branches through acyclic control flow and
nonrecursive calls. A gate call contributes the count for its entire body,
including nested calls, once per broadcast lane. Controls can supply the
width. A procedure taking a whole register runs once. If a call count is
unknown or overflows, the report keeps the local certificates and withholds
the whole-program bound. Both analyses withhold the bound for unsupported
payloads (including channels), captured oracles or unproved effects.
For example, the matrix `2I` after an approximate rotation can double
its error. Counting that rotation once could underestimate the result.
Unproved loops and measurement or reset paths can likewise leave only
local certificates. Exhausting an analysis budget never establishes
termination. When the proof succeeds, the bound is the maximum number
of executed replacements times the requested local epsilon.

`Program<Verified>::optimize_zx` scans bounded static Clifford+T windows
within each block. Dynamic operands, parameters, calls and effects stop a window.
Failure or lack of a native-call improvement retains the original instructions;
accepted and skipped reports identify their input occurrences. Both the engine
candidate and its SSA adapter are checked for complete exact matrix equality.
These transformations can change resource consumption, so a successful
mathematical equivalence claim does not promise the same point of interpreter
budget exhaustion.

## Checking numerical changes

The compiler tests replay small circuits one basis column at a time
with independent scalar arithmetic. They check complex amplitudes,
including phase, on permuted targets, signed controls, inactive sectors
and controlled scalars. The tests require the proposed fusion to occur.
For your solver, include any badly scaled input matrices and compare
the actual observables on the intended deployment. A small residual on
a test circuit supplies no bound for other inputs.

## Source and compiled artifacts

`Program<Executable>::export_source` serializes the immutable original QASM syntax. It does not claim to contain compiler rewrites, Rust capture expressions, or native matrix payloads. Unsupported textual payloads produce an explicit export error.

`export_compiled(ArtifactLimits)` serializes the optimized SSA, scalar capture bits, exact targets, numerical payloads, oracle banks and numerical admission tolerances, source locations, original finite binding/provenance records, conventions, publication identity and resource limits. Its SHA-256 envelope detects corruption; it is not a mathematical certificate.

`Program<Executable>::load_compiled` checks the version and conventions, checks the digest, applies caller resource limits, independently verifies the executable SSA and source syntax, validates captures and payload interfaces, and reconstructs numerical/oracle admissions. It retains the serialized executable graph even when it differs from source syntax. Native resources and prepared dispatch records are rebuilt.

Compiled artifacts and the templates embedded by circuit macros share storage
version 7, which stores linear qubit values and the order token. Version 6
files are refused. Rebuild from source and recompile macro invocations.
`ArtifactError::Incompatible { found, needed }` reports both versions.
`ArtifactError::IncompatibleConventions` means that the version matches but the
file disagrees about conventions such as full phase or signed controls.

A rewrite may remove the highest numbered operation, leave gaps, or allocate
new occurrences. The artifact saves the original owner, qubit and parameter counts,
the occurrence limits before and after rewrites, and the full provenance node
count. The loader checks each recorded identity against its own range. A source
leaf must name an original operation. A replacement may use a later number.
Only nodes reachable from surviving operations or local certificates are
stored, so a certified rewrite remains traceable even if it emitted no gates.

Export and load check a rotation certificate against that history. An empty
replacement consumes the input ID. Otherwise the first gate reuses that ID
and the remaining gates receive consecutive fresh IDs. Later rewrites may
delete those gates or keep an ID with provenance tracing back to the
certified rewrite. Execution order can change independently of allocation
order.

Persisted rotation records have the explicit scope `HistoricalLocalCertificate`. They retain original input/output identities, occurrences, interfaces and emitted operation identities, and their local target/candidate relation is independently checked on load. They grant no current-executable equivalence or whole-program error capability after later rewrites. Finite-region synthesis attaches these records to immutable provenance, so binding, normal common-program import and compiled export retain them automatically.

Artifact admission uses conservative decoded-storage bounds before deserialization, aggregates matrix/oracle reconstruction storage, and reserves only remaining storage for certificate verification. These bounds can reject an artifact whose encoded text fits the byte limit; serialized size alone is not a heap budget. Duplicate serialized payload values may reconstruct as separate allocations and are charged separately.
