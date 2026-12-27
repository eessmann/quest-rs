# Contributing

## Development environment

Use the rolling nightly in `rust-toolchain.toml`, CMake 3.28+, a C++20 compiler,
and an installed QuEST 4.3.x package with binary64 precision and deprecated APIs
disabled. The full workspace also needs serial HDF5. See the
[build instructions](README.md#build) for installed packages and the optional Nix
shell, or the [Grace Hopper guide](docs/grace-hopper.md) for manual/Spack
dependencies and CUDA.
See [native tooling](docs/native-tooling.md) for module-based builds, diagnostic
receipts, Cargo target isolation and local/Slurm MPI test supervision.

Run commands from the repository root in a configured native environment or
the optional `devenv shell`. Record `rustc -Vv` and the native configuration with
validation results. Linux GNU and aarch64/x86_64 Darwin need separate native
validation; the optional optimizer process client is Linux-only.

## Repository layout

The root is a virtual Cargo workspace of 20 crates grouped under six domain
folders (`runtime/`, `compiler/`, `numerics/`, `qsvt/`, `solvers/`, `tooling/`);
the [crate table](README.md) describes the packages and
[ADR 0024](docs/adr/0024-group-workspace-crates-and-fold-thin-wrappers.md)
records the earlier grouping and folded wrappers, and
[ADR 0025](docs/adr/0025-adopt-bounded-workspace-libraries-and-graduate-quest-mathcore.md)
records graduating `quest-mathcore` into `numerics/` alongside bounded
library substitutions (`petgraph`, `faer`, `dashu-ratio`). Common implementation locations are:

- `crates/runtime/quest/src/`: environments, typed registers, preparation and execution.
- `crates/compiler/quest-language/`: checked semantics, typed builders, `symbolic` exact angles, `qasm` OpenQASM 3.1 import/export, SSA and quantum regions.
- `crates/compiler/quest-compile/`: canonical compiler API and macros, staged programs, specialization, optimization, optional `optimizer` process client (`workers`), and portable artifacts.
- `crates/compiler/quest-macros/`: checked token templates.
- `crates/numerics/quest-numerics/` and `crates/numerics/quest-polynomial/`: checked arithmetic, enclosures, AD, root coverage, static expressions and approximation certificates.
- `crates/compiler/quest-synthesis/` and `crates/compiler/quest-math/`: bounded candidate generation and independent exact verification.
- `crates/qsvt/quest-qsp/` and `crates/qsvt/quest-qsvt/`: response synthesis, frozen numerical certification and typed transformation routes.
- `crates/solvers/quest-cfd/src/` organizes `geometry`, `polynomial`, `physical_space`, `configuration_space`, `cases`, `lift` (value/adapters), `lifting` (recipes/certificates), `histories`, `readout`, `resources` and `solve` as domain directories, plus the optional `src/bin/quest-cfd.rs` binary (`--features cli`). `lib.rs` exports those modules and `CfdError` directly.
- `crates/runtime/quest-build/`: installed native configuration and executable runtime paths.
- `crates/runtime/quest-sys/src/cxx_bindings/`: C++ adapters and the low-level CXX bridge.
- `crates/tooling/xtask/`: binding generator, templates and native consumer validation.
- `crates/runtime/quest/examples/` and `crates/runtime/quest-sys/examples/`: runnable examples.
- `docs/book/`: user guide, with source snippets from examples and tests.

See the [domain import migration guide](docs/domain-import-migration.md) and
[ADR 0023](docs/adr/0023-schedule-bounded-beam-search-and-organize-crate-domains.md)
for the domain layout across `quest-language`, `quest-compile`, `quest`,
`quest-qsvt`, and `quest-cfd`, the curated `quest` compiler surface, and
bounded beam worker scheduling.

### Following a circuit through the compiler

On the structured path, `verify()` consumes a `Program<Constructed>` and returns
a `Program<Verified>`. Calling `compile()` on the verified program returns a
`Program<Executable>`. Finite circuits can also enter through a `QuantumRegion`
and bind parameters before numerical passes.
Use the following map to locate the code responsible for each decision.

| Decision | Implementation |
| --- | --- |
| Capture DSL inputs and import finite regions | [Builder](crates/compiler/quest-compile/src/builder/mod.rs) and [import](crates/compiler/quest-compile/src/builder/import.rs) |
| Verify structured control flow or finite quantum dependencies | [SSA verification](crates/compiler/quest-language/src/ssa/verify/mod.rs) and [quantum regions](crates/compiler/quest-language/src/quantum/) |
| Derive reachable backend requirements and check typed handlers | [Call graph](crates/compiler/quest-language/src/ssa/verify/calls.rs) and [interpreter](crates/compiler/quest-language/src/vm/mod.rs) |
| Preserve exact semantics during rewrites | [Structured passes](crates/compiler/quest-compile/src/structured/) and [region passes](crates/compiler/quest-compile/src/optimize/) |
| Track executable guarantees | [Scoped claims](crates/compiler/quest-compile/src/optimizer_contracts/claim.rs) and [selected steps](crates/compiler/quest-compile/src/beam/path.rs) |
| Count shared matrix allocations | [Retained storage](crates/compiler/quest-language/src/quantum/storage.rs) and [publication allowances](crates/compiler/quest-compile/src/optimizer_contracts/budget/publication.rs) |
| Choose and compose bounded numerical candidates | [Logical estimates](crates/compiler/quest-compile/src/optimize/numerical.rs), [fusion](crates/compiler/quest-compile/src/optimize/fusion/mod.rs) and [terminal scoring](crates/compiler/quest-compile/src/optimize/terminal/mod.rs) |
| Account for work, deployment and opaque communication | [Optimizer budgets](crates/compiler/quest-compile/src/optimizer_contracts/budget/mod.rs) and [target forecasts](crates/compiler/quest-compile/src/optimizer_contracts/cost/mod.rs) |
| Resolve static lanes and replay borrowed requests | [Prepared dispatch](crates/compiler/quest-language/src/vm/execution/prepared.rs) and [interpreter dispatch](crates/compiler/quest-language/src/vm/execution/dispatch.rs) |
| Resolve gate meaning and adjoints | [Gate actions](crates/compiler/quest-language/src/quantum/model/gate.rs) and [requests](crates/compiler/quest-language/src/vm/dispatch.rs) |
| Describe QuEST calls and execute signed controls | [Gate recipes](crates/compiler/quest-compile/src/dispatch_recipe/gate.rs) and [native executor](crates/runtime/quest/src/execution/gate.rs) |
| Reuse prepared native resources and execute | [Preparation ledger](crates/runtime/quest/src/preparation/ledger.rs) and [execution](crates/runtime/quest/src/execution/mod.rs) |

Keep backend costs separate from proofs of equivalence. For example, a
change to a native gate decomposition belongs in the dispatch recipe shared
by scoring and preparation. It should leave the exact gate algebra unchanged.

Run `cargo bench --locked -p quest-compile --bench compiler` for Criterion
measurements of the compiler stages. The prepared replay case uses an
observer backend to isolate interpreter work for 256 signed, controlled
rotations. It excludes parsing, preparation and simulator kernels.
The two `compiler/recipe_` cases visit 256 U gates with two negative controls.
They compare walking a retained recipe with lowering each action during
dispatch. Both consume every native call descriptor without invoking QuEST.

For the [optimizer objectives](docs/book/src/optimization.md#choosing-what-to-count)
run the compiler and prepared CPU cases separately.

```sh
cargo bench --locked -p quest-compile --bench compiler -- compiler/cost_
cargo bench --locked -p quest-rs --bench runtime -- runtime/cost_
```

The compiler cases time a logical estimate, both target forecasts and exact
native scoring. The runtime cases verify the selected program against the
original on every amplitude before timing warm executions. They exclude
preparation and state initialization. Record the deployment and execution
count with any performance claim.

For [optimizer claims and admission](docs/adr/0022-scope-optimizer-claims-and-admit-live-resources.md),
test the public pass or optimizer report against the actual executable
snapshots. Exercise an exact limit and a one-unit shortfall, then check the
live ledger before and after dropping the outcome. Cover a losing product
and a shared input. Preserve the [independent scalar evaluator](crates/compiler/quest-compile/tests/differential/reference.rs)
when changing product realization. Require the intended rewrite before
comparing every complex basis column, including phase and inactive sectors.

```sh
cargo nextest run --locked -p quest-language --test matrix_storage
cargo nextest run --locked -p quest-compile --all-features --test differential --test fusion_limits --test publication_leases --test terminal_contract --test structured_terminal
cargo bench --locked -p quest-compile --bench compiler -- compiler/terminal_
```

The [terminal cases](crates/compiler/quest-compile/benches/compiler/terminal.rs)
check the actual publication and report work, peak and retained bytes
before timing. Compare the [recorded configuration and limits](docs/verification/2026-12-23-optimizer-publication.md)
when repeating these CPU measurements. Native preparation and execution
need separate experiments.

## Checks

```sh
cargo build --workspace --locked
cargo nextest run --workspace --locked
cargo test --doc --workspace --locked
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo run --locked -p xtask -- generate-quest-bindings --check
cargo run --locked -p xtask -- check-native-consumers
mdbook build docs/book
```

The measurement fixtures' Python tests need Python 3.12 or later and `tomli-w`:

```sh
python3 -m venv /tmp/quest-measurement-tools
/tmp/quest-measurement-tools/bin/python -m pip install -r docs/verification/fixtures/requirements.txt
/tmp/quest-measurement-tools/bin/python docs/verification/fixtures/run_tests.py
```

For Linux all-feature acceptance, use either a system-installed MPI/SUBCOMM
QuEST with matching MPICH and serial HDF5, or `devenv --clean shell`, which
selects these dependencies together. Run:

```sh
cargo build --workspace --all-features --locked
cargo nextest run --workspace --all-features
cargo test --doc --workspace --all-features --locked
cargo nextest run -p quest-qsp --all-features --release --run-ignored only
cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
cargo check --locked --manifest-path docs/verification/fixtures/native-mpi-consumer/Cargo.toml
cargo run --locked -p quest-rs --example minimal
```

`devenv --clean test` runs the first four commands and the minimal example.
Formatting, binding freshness and installed native consumer checks from the
preceding list remain part of acceptance. Preserve failures and identify the
exact Rust, QuEST, MPI and HDF5 installations in the verification record.

Keep separate, initially empty Cargo target directories for the two Linux
environments. For Fedora's installed MPICH, an isolated system shell can be
started with the following command (replace the QuEST prefix):

```sh
env -i HOME="$HOME" USER="$USER" LANG=C.UTF-8 \
  PATH="$HOME/.cargo/bin:/usr/lib64/mpich/bin:/usr/bin:/bin" \
  QUEST_ROOT=/path/to/installed/quest MPICC=/usr/lib64/mpich/bin/mpicc \
  CMAKE_PREFIX_PATH=/usr/lib64/mpich \
  PKG_CONFIG_PATH=/usr/lib64/mpich/lib/pkgconfig CC=/usr/bin/cc CXX=/usr/bin/c++ \
  CARGO_TARGET_DIR="$PWD/target/system-all-features" \
  bash --noprofile --norc
```

This clears inherited Nix, HDF5 and loader overrides; Fedora's serial HDF5 is
discovered automatically. Use the corresponding package paths on other hosts.
For the Nix lane, set its target directory inside the clean shell:

```sh
devenv shell --clean -- bash -c \
  'export CARGO_TARGET_DIR="$PWD/target/devenv-all-features"; exec bash --noprofile --norc'
```

Run the acceptance commands above from each shell. The explicit `--` separates
devenv options from the invoked command. Native ABI checks verify that QuEST's
loaded MPI library matches the compiler wrapper selected by `MPICC`.

Nextest does not run doctests; run them separately. Native consumer checks
default to CPU. Use `--backends cpu,omp,gpu` when those native backends and host
devices are available. Run the feature combinations affected by a change; MPI
requires an MPI/SUBCOMM-enabled QuEST installation.

For an MPICH installation, select its compiler wrapper explicitly
before running the MPI integration tests:

```fish
set -gx MPICC /path/to/mpich/bin/mpicc
fish_add_path --prepend /path/to/mpich/bin
cargo nextest run -p quest-rs --features mpi --test collective_step_mpi --test collective_owners --locked
```

Replace the placeholder with the wrapper and launcher directory from the MPI
installation used by QuEST. Discovery follows the locked rsmpi dependency:
`MPI_PKG_CONFIG`, then `CRAY_MPICH_DIR`, then `MPICC`, then fallback probes.
Keep module-provided compiler and header settings; when explicitly selecting a
different MPI through `MPICC`, remove higher-priority MPI selectors first.
Native and generated-Rust ABI witnesses reject incompatible selections. The clean Linux
devenv supplies the absolute development-output wrapper and matching binary-output
launcher itself. System serial HDF5 can be autodetected with `HDF5_DIR` unset;
devenv selects its pinned serial package explicitly. QuEST's installed runtime
paths must resolve native dependencies with loader overrides cleared.

MPI tests require local networking, including the two- and four-rank subprocess
tests; run them outside a sandbox that blocks local MPI communication.

### Choosing tests

Prefer property tests for behavior that holds across inputs. Use `proptest`
with an independent reference or invariant and make failures reproducible.
Cover invalid inputs and lifecycle changes. Keep explicit regressions and
required boundary cases.
Name tests after behavior and use explicit numerical tolerances.
For small bounded Rust rules, prefer a Kani proof when exhaustive checking
is practical. See [ADR 0040](docs/adr/0040-prefer-property-tests-and-bounded-kani-proofs.md)
and the [testing plan](docs/testing-plan.md). Kani is planned separately
from the acceptance commands above.

Use `googletest` with `#[gtest]` for runtime assertions and build-helper
regressions. A [property test](crates/compiler/quest-compile/tests/differential.rs)
can run a `proptest` runner inside `#[gtest]`. Compile-fail harnesses use `#[test]`.
Preserve the serialized `quest-sys` group in `.config/nextest.toml` and existing
subprocess isolation. No numerical coverage threshold is configured.

## Style and ownership

Use rustfmt with four-space Rust indentation. Prefer `snake_case` for functions
and modules, `UpperCamelCase` for types, and `SCREAMING_SNAKE_CASE` for constants.
Format C++ with `crates/runtime/quest-sys/.clang-format` (Chromium, C++20).

Do not use out-parameters. A function returns everything it produces, using a
tuple or a named struct for several values, and carries partial results that the
caller needs after a failure in its error type. A `&mut` argument is for state the
caller already owns and the function updates, such as a work budget, a register or
a writer; it must not exist only to carry a result back. The one exception is a
signature fixed by a foreign interface or an external trait.

Preserve `QuestResult` error propagation and RAII ownership. Destroy native
handles before finalizing their environment. Document caller-visible behavior
changes and keep examples consistent with the public API.

## Generated bindings

Edit generator logic/templates and
`crates/runtime/quest-sys/generated/generated_adapters.json`, then run:

```sh
cargo run --locked -p xtask -- generate-quest-bindings
```

Commit generated bindings and API manifests with the generator changes.
Generation requires matching Clang and libclang; set `CLANG` and `LIBCLANG_PATH`
when discovery needs an explicit selection. Append `--check` to verify freshness
without rewriting files.

## Documentation and changes

Keep current usage in the [user guide](docs/book/src/index.md), crate READMEs and
[setup guides](docs/README.md). Put reproducible technical measurements in
[verification records](docs/verification/README.md), with configuration, commands,
results and limitations. Keep temporary build output outside the documentation.

Use short, imperative commit subjects and focused changes. Pull requests should
explain resulting behavior, link relevant issues, list validation results and
identify the QuEST version/configuration used. Include generated artifacts when
bindings change.
