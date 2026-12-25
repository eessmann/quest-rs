# Adopt bounded workspace libraries and graduate `quest-mathcore`

The workspace still kept a 100% quest-owned exact algebra crate under
`crates/vendor/mathcore`, carried hand-rolled dense LU/Gauss-Jordan kernels in
`quest-cfd` and bit-level binary64/rational rounding in `quest-language`,
enabled unused `petgraph` defaults, and ran per-edge reachability DFS inside
`QuantumFlow::analyze`. At the same time, repeated proposals to swap internal
algorithms for external CAS, sparse, AD, or parsing crates risked weakening
resource admission, determinism, error semantics, MIT licensing, or
independent verification under
[ADR 0002](0002-independent-verifiers-are-deliberate-duplication.md).

## Decision

### Library-substitution bar

Adopt an existing workspace dependency in place of custom code only when it
removes real code while preserving:

1. **Fallible admission or conservative pre-admission** for storage and work
   under explicit caller limits.
2. **Determinism** across run orders, index slots, and thread scheduling.
3. **Typed error semantics** with no unguarded panicking lookups or silent
   truncation/overflow.
4. **Independent verification boundaries** per
   [ADR 0002](0002-independent-verifiers-are-deliberate-duplication.md).
5. **Net code reduction** without compatibility shims
   ([ADR 0001](0001-no-compatibility-shims.md)) or incompatible licenses.

### Graduate `quest-mathcore` (superseding ADR 0024's `vendor/` entry)

Move `crates/vendor/mathcore` to `crates/numerics/quest-mathcore` at version
`0.1.0` with Rust library name `quest_mathcore`, superseding the
`crates/vendor/mathcore` layout entry in
[ADR 0024](0024-group-workspace-crates-and-fold-thin-wrappers.md). Remove the
legacy `mathcore` Cargo alias, `crates/vendor/`, and `.cargo_vcs_info.json`,
and migrate all six workspace consumer crates and live documentation together.
Retain a concise historical MIT provenance and Nonanti attribution notice in
`crates/numerics/quest-mathcore/UPSTREAM.md` and `LICENSE`; leave historical
`docs/verification/` records untouched.

```text
crates/numerics/{quest-mathcore, quest-numerics, quest-polynomial}
```

- **Upstream `Nonanti/mathcore` audit**: Audited at `master` commit
  `78141f3`. Upstream remains at `v0.3.1` with only CI/README tweaks and a
  `no_std + alloc` / WASM portability example for its approximate CAS. Zero
  lines of upstream code remain in `quest-mathcore`, so nothing is pulled from
  upstream.
- **`symbolica` and other CAS rejections**: Reject `symbolica` because its
  proprietary source-available license requires license keys incompatible with
  MIT distribution and CI, and its contract does not match `quest-mathcore`'s
  bounded, pre-admitted exact affine, multivariate, source-guarded,
  interval-lowering, and simplex-predicate model. Reject other surveyed
  symbolic/CAS crates (`numerica`, `exmex`, `egg`, `feanor-math`) on the same
  boundary and contract mismatch.

### Harden `petgraph 0.8` and reuse SSA dominance in `QuantumFlow`

Keep `petgraph 0.8` (`0.8.3` locked) for SSA call verification, SSA dominance,
`QuantumRegion` dependency storage/reachability, and mandatory projection
acyclicity, and disable unused defaults (`default-features = false`,
`features = ["std"]`, dropping `graphmap`, `matrix_graph`, and
`stable_graph`). Because `petgraph 0.8.3` lacks `try_reserve` on graphs and
algorithms (only `UnionFind` supports it) and `simple_fast` exposes no
per-step work callback, enforce conservative pre-admission before invoking
`petgraph`:

- **`QuantumRegion` graph and limits**: Switch `QuantumRegion` from
  `StableDiGraph` (32-bit default index) to `DiGraph` with `usize` indices,
  retaining parallel edges and distinct `DependencyKind` weights (`DiGraphMap`
  is rejected because it overwrites edge weights per `(u, v)` and would drop
  obligations or overwrite reachable call edges in SSA verification). Add
  `ProgramLimits::max_dependencies` (default `4 << 20`) enforced in both
  `QuantumRegionBuilder::depend` and `QuantumRegion::from_parts`. Make
  `QuantumRegion::has_dependency(x, x)` explicitly irreflexive (`Ok(false)`).
- **Checked node lookups**: Replace panicking `graph[idx]` indexing in SSA
  call verification and `QuantumRegion` with checked `.node_weight` /
  `.node_weight_mut` lookups returning typed errors.
- **Mandatory projection obligations**: In `validate_mandatory_projection`,
  keep distinct typed obligations (`Classical`, `Stochastic`, `Explicit`)
  separate in the `BTreeSet` keyed by `(before, after, rank)` while
  collapsing identical duplicates. Deduplicate `(before, after)` pairs before
  inserting into the unit-weight cycle-check `DiGraph` so `toposort` stack
  depth is bounded by unique vertices/edges rather than parallel duplicates.
  Count mandatory edges before allocating the graph, size capacity to
  mandatory edges only, and tighten `projection_storage_bytes` to cover the
  mapping, retained obligations, node index map, graph storage, and `toposort`
  buffers.
- **`QuantumFlow` dominance reuse**: Expose the existing SSA `Dominance`
  builder internally in `quest-language` and compute per-region dominance once
  per region in `QuantumFlow::analyze` instead of running a per-edge DFS.
  Pre-charge conservative worst-case work and byte estimates (covering the
  per-region graph, dominator tree, and Euler-tour intervals) against
  `QuantumFlowLimits` before calling `simple_fast`.
- **Custom Kahn schedulers retained**: Keep `QuantumRegion`'s min-heap Kahn
  scheduler (canonical public `OccurrenceId` order independent of internal
  node slots, required by `UnitaryCircuit::adjoint`) and `BoundRegion`'s
  dynamic predecessor-affinity commutation scheduler (with per-step budget
  charging).

### Adopt sequential `faer 0.24` partial-pivoting LU in `quest-cfd`

Add `faer` (`0.24.4` locked, `default-features = false`,
`features = ["std", "linalg"]`) to `quest-cfd` and replace the hand-rolled
complex Gaussian elimination in `solve_reference` and complex Gauss-Jordan
inversion in `reference_spectrum` with one private sequential helper
(`crates/solvers/quest-cfd/src/histories/lu.rs`, `Par::Seq`,
`Spec::default()`):

- **Fallible allocation and admission**: Plan padded-column matrix capacity
  (`temp_mat_scratch`), `perm`/`perm_inv` index buffers, and peak `dyn_stack`
  scratch before allocating. Allocate matrices with `Mat::new` +
  `try_reserve` + `resize_with`, permutations with `try_reserve_exact`, and
  scratch with `MemBuffer::try_new`.
- **Singularity and finiteness guards**: `faer`'s `lu_in_place` divides by
  `matrix[(row, row)].recip()` without rejecting zero pivots, so inspect every
  `U` diagonal entry immediately after factorization and reject exact zero or
  nonfinite pivots with no arbitrary pivot-magnitude cutoff. Check finiteness
  of every output entry before returning.
- **`gemm` packing caveat**: Above `PartialPivLuParams::recursion_threshold`
  (16), or whenever `faer` calls `gemm`, `gemm-common` lazily initializes a
  per-thread thread-local `L2_SLAB` packing buffer outside `StackReq` and
  `LuPlan::bytes`. This matches the existing bounded trade-off in
  `quest-polynomial` (`PivotedQr`) and `quest-qsvt` (`Svd`,
  `DenseEncodingBuilder`).
- **Unchanged independent verifiers**: Keep `solve_reference`'s independent
  sparse-matvec residual check and `reference_spectrum`'s outward `maryada`
  interval `check_inverse` certificate untouched per
  [ADR 0002](0002-independent-verifiers-are-deliberate-duplication.md).
- **Remaining `quest-cfd` kernels stay custom**: Retain `bdm::solve`, `RowQr`,
  `chart`, simplex `chart`, reference-element Cholesky, `reference_rk4`, and
  compile-time quadrature tables because they are smaller than a wrapper,
  require exact `Vec::capacity()` auditing or transactional rollback, or stay
  independent under ADR 0002.

### Adopt `dashu-ratio` conversion and clean `quest-macros`

In `quest-language`'s `rational::convert`, replace hand-rolled
`dyadic_from_bits` and `to_f64` bit manipulation with locked `dashu-ratio`
(`0.6.1`): `RBig::try_from(f64::from_bits(bits)).ok()` and
`Some(value.to_f64().value()).filter(|x| x.is_finite())`, preserving IEEE 754
single-rounding, subnormals, signed underflow zero, and overflow rejection.
Remove the unused `num-traits` dependency from `quest-macros`.

### Keep remaining workspace algorithms custom

Dense EVD/SVD/QR/matmul (`faer`), FFT (`rustfft` `6.4.1`), binary64 intervals
(`maryada` `0.2.1`), and ZX simplification (`quizx` `0.3.0`) are already
delegated where compatible. Remaining algorithms in `quest-numerics`,
`quest-polynomial`, `quest-qsp`, `quest-qsvt`, `quest-math`,
`quest-synthesis`, `quest-compile`, and `quest-language::syntax` stay custom
because of ADR 0002 verifier independence, generic fallible/budgeted/interval
or multi-precision `Backend` traits (which `num-dual`, `autodiff`, `rustfft`,
`sprs`, and `faer::sparse` cannot implement), MPI collectives, OpenQASM 3.1
capture and limit enforcement (missing in `oq3_syntax`), or specialized
quantum/algebraic algorithms.

## Alternatives and consequences

- **Leaving `quest-mathcore` under `crates/vendor/`** invited confusion with
  upstream `Nonanti/mathcore` and kept an unused `mathcore` alias and VCS
  metadata. Graduating it reflects actual ownership with zero compatibility
  shims.
- **Rewriting custom Kahn schedulers or dropping parallel obligations** would
  either break canonical `OccurrenceId` scheduling / dynamic affinity charging
  or silently lose mandatory ordering reasons.
- **Adding a pivot-magnitude threshold to `faer` LU** would falsely reject
  small-magnitude well-conditioned stored histories; exact zero/nonfinite
  checks plus the independent residual and interval `check_inverse` verifiers
  handle singularity and conditioning cleanly.
- **Out of scope**: Upgrading `quizx` from `0.3` to `0.4` and fixing the
  latent nested-`Conditional` classical/stochastic dependency edge omission
  observed in `QuantumRegion::from_parts` and
  `SemanticOperation::stochastic()` (for nested conditionals admitted by
  `validate_operation` up to depth 64) are excluded from this decision and
  tracked separately. `GLOSSARY.md` and historical `docs/verification/`
  records remain unchanged.

Decided in [Graduate quest-mathcore, harden petgraph, and adopt faer and dashu-ratio](https://github.com/eessmann/quest-rs/issues/97)
and its [decision comment](https://github.com/eessmann/quest-rs/issues/72#issuecomment-8063271654).
