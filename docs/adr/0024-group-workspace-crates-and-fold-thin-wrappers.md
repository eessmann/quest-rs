# Group workspace crates and fold thin wrappers

The workspace had grown to 24 flat directories under `crates/`. Four of them
were thin packages with a single owning domain: `quest-symbolic` only wrapped
exact angle obligations consumed inside `quest-language`, `quest-qasm` had one
library consumer (`quest-language` syntax/semantics) and was re-exported by
`quest-compile`, `quest-optimizer-client` only served `quest-compile`'s
optional `workers` feature, and `quest-cfd-cli` was a single binary over
`quest-cfd`. At the same time, reading `crates/` gave no visual map of which
packages belonged to the native runtime, compiler stack, numerics core,
QSP/QSVT stack, solvers, tooling, or vendored upstream code.

## Decision

### Fold four thin crates into their owning packages (24 → 20)

Apply the crate-boundary rule: keep a separate crate only when it defines a
distinct dependency or build boundary (proc-macro, build script / CXX bridge,
optional worker executable/protocol, heavy optional HDF5/CLI dependencies, or
an independent verifier boundary under
[ADR 0002](0002-independent-verifiers-are-deliberate-duplication.md)). Under
this rule and [ADR 0001](0001-no-compatibility-shims.md) (no forwarding
crates or compatibility shims):

1. **`quest-symbolic` → `quest_language::symbolic`**
   (`crates/compiler/quest-language/src/symbolic/`): keeps independent
   `source.rs` replay separate from `mathcore::exact` and preserves
   `AFFINE_PROVENANCE.md` and `LICENSE.mathcore` in `quest-language`.
2. **`quest-qasm` → `quest_language::qasm`**
   (`crates/compiler/quest-language/src/qasm/`): keeps the pinned
   `stdgates.inc` / `stdgates.upstream.inc` sources and license intact;
   `quest-compile` re-exports `pub use quest_language::qasm;`.
3. **`quest-optimizer-client` → `quest_compile::optimizer`**
   (`crates/compiler/quest-compile/src/optimizer/`): gated by `feature = "workers"`
   with Linux-only optional `rustix`. `quest-optimizer-protocol` and
   `quest-optimizer-worker` remain separate crates so the optional worker
   executable stays isolated from the compiler graph.
4. **`quest-cfd-cli` → `quest-cfd` (`[[bin]] name = "quest-cfd"`, feature `cli`)**:
   keeps `clap` optional behind `cli` (and in `[dev-dependencies]` for
   existing examples/tests) and removes the duplicate `build.rs`.

`quest-math` and `quest-synthesis` remain separate crates per
[ADR 0002](0002-independent-verifiers-are-deliberate-duplication.md) so exact
verification never merges into candidate generation.

### Group the 20 surviving crates under six domain folders plus `vendor/`

```text
crates/runtime/{quest, quest-sys, quest-build}
crates/compiler/{quest-language, quest-macros, quest-compile, quest-math,
                 quest-synthesis, quest-optimizer-protocol, quest-optimizer-worker}
crates/numerics/{quest-numerics, quest-polynomial}
crates/qsvt/{quest-qsp, quest-qsvt, quest-qsvt-io, quest-qsvt-cli}
crates/solvers/quest-cfd
crates/tooling/{xtask, quest-test-support}
crates/vendor/mathcore
```

Package names (`quest-rs`, `quest-language`, `quest-compile`, etc.) and Rust
library names remain unchanged; only directory paths and the four folded module
paths changed. Historical `docs/verification/*` records and
`benchmarks/architecture/2026-09-29-final/*` are left untouched as dated
evidence.

## Alternatives and consequences

- Keeping 24 flat crates preserved old paths in documentation and external
  `path = "..."` references, at the cost of four single-owner wrapper
  packages and an ungrouped top-level `crates/` listing.
- Merging `quest-optimizer-protocol` or `quest-math` into `quest-compile`
  would couple the worker wire format or independent verifier to the compiler
  crate graph, violating the boundary rule and ADR 0002.
- Moving crates one level deeper adds one `..` segment to relative paths in
  crate READMEs, mdBook `{{#include}}` directives, and workspace-root
  discovery (`CARGO_MANIFEST_DIR` parent traversals in `xtask` and renamed
  macro tests). All live references and checks are updated in the same change.
- Callers that previously invoked `cargo run -p quest-cfd-cli -- ...` now run
  `cargo run -p quest-cfd --features cli -- ...` (adding `quantum` when
  needed). Callers that depended on `quest-symbolic`, `quest-qasm`, or
  `quest-optimizer-client` migrate directly to `quest_language::symbolic`,
  `quest_language::qasm`, and `quest_compile::optimizer` (with `workers`).
