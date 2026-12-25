# MathCore historical provenance

`quest-mathcore` (version `0.1.0`, Rust library name `quest_mathcore`) lives in
`crates/numerics/quest-mathcore/` and is 100% quest-owned. **Zero lines of
upstream `Nonanti/mathcore` 0.3.1 remain** in the crate.

Historically, quest-owned bounded exact affine algebra was introduced in a
maintained fork of crates.io `mathcore` 0.3.1
(`https://static.crates.io/crates/mathcore/mathcore-0.3.1.crate`, SHA-256
`367d848a146b75a63af4fc2eafd6791327a662ccb4ff5965220fcfa7dfa1c96f`, upstream
commit `d13a333a6c69a231f210cdc3fb1c4843ee7bd2eb`) at quest-rs commit
`7148ccaa47e9e39506d62ba1e441d657040b83f8`, formerly
`crates/vendor/mathcore/src/exact/mod.rs` and `tests/exact_affine.rs`. That
engine was extracted into `quest_language::symbolic` (originally as
`quest-symbolic`) during the 2026-09-29 architecture overhaul, and relocated
back with the current Dashu engine during the 2026-10-05 consolidation. The
old approximate CAS, epsilon simplifier, parsers, evaluators, feature layout,
and legacy dependency graph were removed and are not restored.

The original upstream MIT license and Nonanti copyright notice are preserved in
`LICENSE` for historical attribution. The legacy `.cargo_vcs_info.json` and
`mathcore` Cargo alias were removed when `quest-mathcore` graduated into
`crates/numerics/`.

## Upstream and alternative audits

- **Upstream `Nonanti/mathcore`** (`master` commit `78141f3`): audited and
  remains at `v0.3.1` with only CI/README tweaks and a `no_std + alloc` / WASM
  example, so nothing applies to `quest-mathcore`.
- **`symbolica`**: evaluated and rejected — its proprietary source-available
  license is incompatible with MIT distribution, and its contract does not match
  `quest-mathcore`'s bounded exact/scoped algebra model.

## Current scope

All current `quest-mathcore` modules are available without optional feature
flags: neutral backend contracts, ordered static expression nodes, bounded
dynamic expressions, sparse multivariate exact polynomials, and the 2026-10-06
neutral affine-simplex predicates (see [GEOMETRY.md](GEOMETRY.md)).
`quest_language::symbolic` retains independent source replay and binding checks.
Numerical implementations and interval-bearing errors remain owned by
`quest-numerics`; no native QuEST code participates in this algebra layer.
