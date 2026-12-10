# Propagating the native capability cfg beyond `quest-sys`

Research for [#17](https://github.com/eessmann/quest-rs/issues/17). This branch
is for reference only and will not be merged.

## Question

`quest-sys` (`links = "QuEST"`) finds out at build time whether the installed
QuEST has MPI and subcommunicators. It emits `cfg(quest_native_mpi)` for itself
and `cargo::metadata` keys for its dependents. How can that cfg, and the runtime
library paths (RUNPATH link arguments), reach the build scripts and code of crates
that depend on `quest` but not on `quest-sys`? Today those are `quest-qsvt-cli`
and `quest-cfd`. The goal is to do this without every crate re-running the CMake
discovery.

## Short answer

- **Cargo has no transitive channel for this.** `cargo::metadata` reaches only the
  build scripts of *immediate* dependents of a package that declares `links`.
  `cargo::rustc-cfg` affects only the emitting package's own targets.
  `cargo::rustc-link-arg` affects only the emitting package's own binaries, tests,
  examples and benches. Of the build-script outputs involved here, only `-L` search
  paths pass to dependents transitively. In 2021 the Cargo team decided on purpose
  that a dependency must not change a dependent's link line unless the dependent
  opts in.
- **So each crate that needs the cfg or the RUNPATH must still have a build
  script. That script must read the values from an *immediate* dependency's
  metadata.** There are two ways to give it such a dependency:
  1. **Relay through `quest`.** Give `quest` its own `links` key. Its build script
     re-emits `quest-sys`'s metadata under that key. `pyo3` does this
     (`links = "pyo3-python"`, forwarding `pyo3-ffi`'s config), and so do
     `esp-idf-hal`/`esp-idf-svc` (relaying `esp-idf-sys`'s cfg and link args).
     Cargo accepts `links` on a crate with no native library, as long as the crate
     has a build script (verified below).
  2. **Add a direct edge to `quest-sys`.** `quest-qsvt-cli` and `quest-cfd` take
     `quest-sys` as an optional normal dependency only to receive `DEP_QUEST_*`.
     `tokio-openssl` and `curl` do this with `openssl-sys`.
- Either way, one helper in `quest-build` replaces `discover_from_env` in
  `quest`, `quest-qsvt-cli` and `quest-cfd`. It turns the metadata into
  `rustc-check-cfg`, `rustc-cfg` and `rustc-link-arg` lines, like
  `pyo3_build_config::use_pyo3_cfgs` + `add_libpython_rpath_link_args` and
  `embuild::espidf::sysenv::output` do. CMake discovery then runs only in
  `quest-sys`.
- Features cannot carry a fact that a build script discovered. The unstable
  `-Zany-build-script-metadata` drops the need for `links`, but it is nightly-only
  and still reaches immediate dependents only. A `macro_rules!` gate exported from
  `quest` (the `k8s-openapi` pattern) can carry the cfg to downstream *code*
  without a build script. It cannot carry runtime paths.

## How it works today (local code, read-only)

- `crates/quest-sys/build.rs`: when the `mpi` feature is on it calls
  `quest_build::discover_from_env()`, then `build_bridge` (which discovers again
  with bridge inputs). It then calls `emit_native_capability_cfg()` and checks that
  the two results agree. `emit_native_capability_cfg` (`crates/quest-build/src/package.rs`)
  prints `rustc-check-cfg`/`rustc-cfg=quest_native_mpi` and
  `cargo::metadata=mpi_enabled=…` and `subcommunicators_enabled=…`.
  `emit_cargo_link_metadata` prints `rustc-link-search`/`rustc-link-lib` and calls
  `emit_runtime_paths()` (`rustc-link-arg` for RUNPATH and evaluated link options).
- `crates/quest/build.rs` reads `DEP_QUEST_MPI_ENABLED` and
  `DEP_QUEST_SUBCOMMUNICATORS_ENABLED` and emits `quest_native_mpi`. It then calls
  `emit_final_target_runtime_paths()`, which is `discover_from_env()?.emit_runtime_paths()`.
  So `quest` also re-discovers, just to get RUNPATHs for its own tests, examples and benches.
- `crates/quest-qsvt-cli/build.rs` (feature `native`): `discover_from_env()` →
  `emit_native_capability_cfg()` + `emit_runtime_paths()`. The `cargo::metadata`
  lines that `emit_native_capability_cfg` prints here go nowhere, because this
  package has no `links` key (see F1 and experiment E3).
- `crates/quest-cfd/build.rs` (feature `quantum`): `discover_from_env()` →
  `emit_runtime_paths()`. Its code does not use `quest_native_mpi` today.
- No workspace crate depends on `quest-qsvt-cli` or `quest-cfd`. Both are leaves.

Each discovery is a CMake configure, a CMake File API read and an ABI admission
compile (`crates/quest-build/src/probe.rs`, `discover_context`). A native MPI
build of the whole workspace therefore runs discovery up to five times.

## Findings

### F1. Metadata reaches only immediate dependents, and only through `links`

- "The metadata is passed to the build scripts of **dependent** packages … Note
  that metadata is only passed to immediate dependents, not transitive
  dependents." The variable name is `DEP_<links>_<KEY>`: it uses the `links`
  value, not the package name.
  ([Cargo Book, the `links` manifest key](https://doc.rust-lang.org/cargo/reference/build-scripts.html#the-links-manifest-key);
  [environment variables for build scripts](https://doc.rust-lang.org/cargo/reference/environment-variables.html#environment-variables-cargo-sets-for-build-scripts))
- The build-script examples say the same about `openssl-sys`: the metadata sets
  `DEP_OPENSSL_VERSION_NUMBER` "in any crates that directly depend on
  `openssl-sys`".
  ([Cargo Book, conditional compilation example](https://doc.rust-lang.org/cargo/reference/build-script-examples.html#conditional-compilation))
- Cargo's source matches the docs. A build-script run depends on "each immediate
  dependency of our package which has a `links` key"
  ([`unit_dependencies.rs` L512–L535](https://github.com/rust-lang/cargo/blob/1534fbf1839759ad4d3dd23829b77f6d34b98dce/src/compiler/unit_dependencies.rs#L512-L535)).
  `connect_run_custom_build_deps` wires only *sibling* dependencies of the
  package, filtered to "Only deps with `links`"
  ([L969–L1060](https://github.com/rust-lang/cargo/blob/1534fbf1839759ad4d3dd23829b77f6d34b98dce/src/compiler/unit_dependencies.rs#L969-L1060)).
  `DEP_<links>_<key>` is set only `if let Some(ref links) = links`
  ([`custom_build.rs` L465–L497, L550–L578](https://github.com/rust-lang/cargo/blob/1534fbf1839759ad4d3dd23829b77f6d34b98dce/src/compiler/custom_build.rs#L550-L578)).
- If a package without `links` emits `cargo::metadata`, Cargo drops it silently
  (no warning; experiment E3).
- Early in [cargo#3544](https://github.com/rust-lang/cargo/issues/3544), a Cargo
  maintainer said transitive exposure was not wanted: "I think we'd only want to
  expose immediate dependencies to build scripts, not transitive".

### F2. Dev-dependency edges carry no metadata

`connect_run_custom_build_deps` skips "dependencies induced via dev-dependencies
since connections between `links` and build scripts only happens via normal
dependencies"
([`unit_dependencies.rs` L1043–L1055](https://github.com/rust-lang/cargo/blob/1534fbf1839759ad4d3dd23829b77f6d34b98dce/src/compiler/unit_dependencies.rs#L1043-L1055)).
Any edge used to receive `DEP_*` must be a normal dependency. An optional one
works when its feature is on.

### F3. `links` on a crate with no native library

- The docs say `links` declares "that the package links with the given native
  library", that its purpose includes "providing a principled system of passing
  metadata between package build scripts", and that "the package must have a
  build script". Cargo allows "at most one package per `links` value".
  ([Cargo Book, the `links` manifest key](https://doc.rust-lang.org/cargo/reference/build-scripts.html#the-links-manifest-key))
- The only hard requirement is the build script. Without one, Cargo fails with
  "package specifies that it links to `delta` but does not have a custom build
  script" (experiment E4). A pure-Rust crate with `links` and a build script that
  only prints metadata builds without warnings, and its dependents receive
  `DEP_<links>_*` (experiment E1).
- Uniqueness is enforced at build time: "multiple packages link to native library
  `{}`, but a native library can be linked only once"
  ([`links.rs`](https://github.com/rust-lang/cargo/blob/1534fbf1839759ad4d3dd23829b77f6d34b98dce/src/compiler/links.rs)).
  Uniqueness without `links` is still an open request:
  [cargo#5920](https://github.com/rust-lang/cargo/issues/5920).
- This use of `links` is common enough to have names. [cargo#3544](https://github.com/rust-lang/cargo/issues/3544)
  ("DEP_FOO_KEY-like system that can work without 'links'", open) gathers reports
  of it, for example "I've ended up adding to a crate a `links` key with a dummy
  value", `k8s-openapi`'s "`links` hack", and CXX-Qt having "'abused' the links key".
  The same thread notes a cost: with `links` on A, "A's build script must complete
  before B's build script runs", which makes the build graph more linear.

### F4. `rustc-cfg` affects only the emitting package

- "The `rustc-cfg` instruction tells Cargo to pass the given value to the `--cfg`
  flag to the compiler … Note that this does *not* affect Cargo's dependency
  resolution. This cannot be used to enable an optional dependency, or enable
  other Cargo features."
  ([Cargo Book, `rustc-cfg`](https://doc.rust-lang.org/cargo/reference/build-scripts.html#rustc-cfg))
- In the source, `add_custom_flags` adds `--cfg`/`--check-cfg` only from
  `find_build_script_metadatas(unit)`, the unit's *own* package build script(s)
  ([`mod.rs` L1782–L1804](https://github.com/rust-lang/cargo/blob/1534fbf1839759ad4d3dd23829b77f6d34b98dce/src/compiler/mod.rs#L1782-L1804)).
  In experiment E1, neither `b` nor `c` saw `a`'s cfg.
- Since Rust 1.80, every package that *uses* a custom cfg must declare it to avoid
  `unexpected_cfgs`. It can declare it from a build script with
  `cargo::rustc-check-cfg`, or statically with
  `[lints.rust] unexpected_cfgs = { check-cfg = [...] }`, which is meant for cfgs
  "not dependent on a build-script".
  ([Cargo Book, `rustc-check-cfg`](https://doc.rust-lang.org/cargo/reference/build-scripts.html#rustc-check-cfg);
  [rustc book, check-cfg Cargo specifics](https://doc.rust-lang.org/rustc/check-cfg/cargo-specifics.html))

### F5. Link arguments stay in their own package; only `-L` is transitive

- `rustc-link-arg` is passed "only when building supported targets (benchmarks,
  binaries, `cdylib` crates, examples, and tests)". `rustc-link-lib`'s `-l` "is
  only passed to the library target of the package".
  ([Cargo Book, `rustc-link-arg`](https://doc.rust-lang.org/cargo/reference/build-scripts.html#rustc-link-arg);
  [`rustc-link-lib`](https://doc.rust-lang.org/cargo/reference/build-scripts.html#rustc-link-lib))
- In the source, `add_native_deps` passes `-L` from every transitive linkable
  dependency's build script (the `build_map` comment: "all dependencies' `-L`
  flags which need to be propagated transitively"). `-l` and link args apply only
  when `key.0 == current_id`, apart from a legacy `cdylib` exception
  ([`mod.rs` L590–L653](https://github.com/rust-lang/cargo/blob/1534fbf1839759ad4d3dd23829b77f6d34b98dce/src/compiler/mod.rs#L590-L653);
  [`custom_build.rs` L1260–L1271](https://github.com/rust-lang/cargo/blob/1534fbf1839759ad4d3dd23829b77f6d34b98dce/src/compiler/custom_build.rs#L1260-L1271)).
  In experiment E1, `a`'s `-Wl,-rpath` did not reach `c`'s binary (no
  RPATH/RUNPATH).
- This is deliberate. In [cargo#9554](https://github.com/rust-lang/cargo/issues/9554#issuecomment-857273888),
  for the Cargo team: "A crate shouldn't be able to silently affect the link
  arguments of the crate depending on it; the crate depending on it should have to
  opt into that by calling a dependency-provided function from its own build
  script or similar. (Such a function could reference metadata provided by the
  dependency …)". Also: "rpath is something that a dependency can't safely set for
  a crate that depends on it". FCP to keep this behaviour:
  [comment](https://github.com/rust-lang/cargo/issues/9554#issuecomment-886947404).
  Later: "We also already have the `DEP_` mechanism, which is enough to support
  manually propagating these arguments via build.rs"
  ([comment](https://github.com/rust-lang/cargo/issues/9554#issuecomment-888426982)).
  The duplicate [cargo#9641](https://github.com/rust-lang/cargo/issues/9641)
  describes the esp-idf workaround: a fake `links` name, with the binary depending
  directly on the -sys crate.
- `cargo run`/`cargo test` add `rustc-link-search` paths to `LD_LIBRARY_PATH`, but
  "Paths outside of the `target` directory are removed". So an installed QuEST
  prefix is not covered, and RUNPATH really is needed.
  ([Cargo Book, dynamic library paths](https://doc.rust-lang.org/cargo/reference/environment-variables.html#dynamic-library-paths))

### F6. Features cannot carry a discovered fact

Build scripts cannot enable features (F4 quote). Features "should be *additive*
… it should usually be safe to enable any combination of features"
([Cargo Book, feature unification](https://doc.rust-lang.org/cargo/reference/features.html#feature-unification)).
A feature can only *request* a capability. A build script can then make the build
fail if the native install lacks it.

### F7. Dependents re-run when upstream metadata changes

A dependent's build-script run is a unit-graph dependency of the upstream
build-script run (F1 source), so its fingerprint follows upstream. In experiment
E2, changing an env var watched only by `a` re-ran `b`'s and `c`'s build scripts
and changed `c`'s cfg. Consumers that read relayed metadata therefore do not need
their own `rerun-if-env-changed` watches for QuEST/CMake inputs.

### F8. Encoding values

Cargo reads build-script output line by line. It skips lines that are not UTF-8,
splits `KEY=VALUE` at the first `=`, and trims trailing whitespace from the value
([`custom_build.rs` L909–L960](https://github.com/rust-lang/cargo/blob/1534fbf1839759ad4d3dd23829b77f6d34b98dce/src/compiler/custom_build.rs#L909-L960)).
A list of link arguments therefore needs a separator or escaping. `pyo3` escapes
newlines in its serialized config. `embuild` joins link args with Unix shell
quoting. `quest_build::runtime_link_args` already rejects paths that contain
`:`, `,` or newlines.

### F9. `-Zany-build-script-metadata` (nightly only)

[cargo#16436](https://github.com/rust-lang/cargo/pull/16436), merged
2025-12-31, lets any build script's `cargo::metadata` reach dependents as
`CARGO_DEP_<dep>_<key>`, with or without `links`
([unstable docs](https://doc.rust-lang.org/nightly/cargo/reference/unstable.html#any-build-script-metadata)).
It is still limited to immediate dependents (same code path, F1). In experiment
E5, `c` saw `CARGO_DEP_B_*` and `CARGO_DEP_E_*` but not `CARGO_DEP_A_*`. With it,
`quest` could relay without `links`, but it still has to relay. It is not usable
on stable. `pyo3`'s manifest names this PR as what "may allow this to be reverted
in the future".

### F10. An exported macro carries the cfg into downstream code

A `#[macro_export] macro_rules!` that is *defined* under `#[cfg(x)]` in crate B
expands according to B's cfg when crate C uses it. A `cfg!(x)` written *inside*
the macro body is evaluated in C, so it does not work (experiment E1:
`cfg_in_body!()` returned `false` in C while `b::B_CAP` was `true`). `k8s-openapi`
generates such macros from its build script (`k8s_if_1_33!`, `k8s_if_ge_1_34!`,
…, each "evaluates to its contents if the `v1_33` feature is enabled, otherwise it
evaluates to nothing") as the build-script-free option for downstream libraries
([docs.rs](https://docs.rs/k8s-openapi/latest/k8s_openapi/);
[`build.rs`](https://github.com/Arnavion/k8s-openapi/blob/943e26b2e96f7051558200203d6cfc84a121c8c0/build.rs)).

### How other -sys ecosystems handle this

| Ecosystem | Mechanism | Beyond the immediate dependent |
|---|---|---|
| `openssl-sys` → `openssl` | `openssl-sys` (`links = "openssl"`) emits `rustc-cfg=osslconf="…"` for itself and `cargo:conf=…`, `cargo:version_number=…` as metadata ([main.rs L384–L388, L445](https://github.com/sfackler/rust-openssl/blob/429c352bd1d2c585488a3657dcb66cb83dba0a9a/openssl-sys/build/main.rs#L384-L388)). `openssl/build.rs` turns `DEP_OPENSSL_CONF` and `DEP_OPENSSL_VERSION_NUMBER` back into the same cfgs ([build.rs L57–L135](https://github.com/sfackler/rust-openssl/blob/429c352bd1d2c585488a3657dcb66cb83dba0a9a/openssl/build.rs#L57-L135)). `openssl-sys` also *relays* `DEP_BSSL_CONF` from its own dependency as its `conf` ([L59–L70](https://github.com/sfackler/rust-openssl/blob/429c352bd1d2c585488a3657dcb66cb83dba0a9a/openssl-sys/build/main.rs#L59-L70)). | `tokio-openssl` lists both `openssl` and `openssl-sys` as dependencies ([Cargo.toml L13–L14](https://github.com/tokio-rs/tokio-openssl/blob/70edf385ad3a2f4efe58fa6077a511da7379c0d0/Cargo.toml#L13-L14)). Its `src/lib.rs` never names `openssl_sys`; the edge exists so that `build.rs` can read `DEP_OPENSSL_VERSION_NUMBER` and emit `ossl111` ([build.rs](https://github.com/tokio-rs/tokio-openssl/blob/70edf385ad3a2f4efe58fa6077a511da7379c0d0/build.rs)). |
| `curl-sys` → `curl` | `curl-sys` (`links = "curl"`) emits `cargo:static=1` and others ([build.rs L90–L93](https://github.com/alexcrichton/curl-rust/blob/2fb602bb1d3a34ded4548cbe8a7c7202b1ab4ba2/curl-sys/build.rs#L90-L93)). `curl/build.rs` reads `DEP_CURL_STATIC`, plus `DEP_OPENSSL_VERSION_NUMBER` through an *optional direct* `openssl-sys` dependency ([build.rs](https://github.com/alexcrichton/curl-rust/blob/2fb602bb1d3a34ded4548cbe8a7c7202b1ab4ba2/build.rs); [Cargo.toml L25](https://github.com/alexcrichton/curl-rust/blob/2fb602bb1d3a34ded4548cbe8a7c7202b1ab4ba2/Cargo.toml#L25)). libcurl version capabilities are opt-in *features* forwarded to `curl-sys` (`upkeep_7_62_0`, `poll_7_68_0`; [Cargo.toml L48–L62](https://github.com/alexcrichton/curl-rust/blob/2fb602bb1d3a34ded4548cbe8a7c7202b1ab4ba2/Cargo.toml#L48-L62)). | Direct `-sys` edge. |
| `libgit2-sys` → `git2` | Capabilities are features (`https`, `ssh`, `vendored`) forwarded from `git2` ([Cargo.toml](https://github.com/rust-lang/git2-rs/blob/6060743ca55617670fa27d4f407310287b748f06/Cargo.toml)). `git2` has no build script. `libgit2-sys` emits `cfg(libgit2_vendored)` and exports it as a function, `pub fn vendored() -> bool { cfg!(libgit2_vendored) }` ([build.rs L25–L60](https://github.com/rust-lang/git2-rs/blob/6060743ca55617670fa27d4f407310287b748f06/libgit2-sys/build.rs#L25-L60); [lib.rs L4913–L4916](https://github.com/rust-lang/git2-rs/blob/6060743ca55617670fa27d4f407310287b748f06/libgit2-sys/lib.rs#L4913-L4916)). `git2::Version` exposes it and runtime `git_libgit2_features` checks ([version.rs](https://github.com/rust-lang/git2-rs/blob/6060743ca55617670fa27d4f407310287b748f06/src/version.rs)). | Runtime values, not cfgs. |
| rsmpi `mpi-sys` → `mpi` | `mpi-sys` has `links = "mpi"` ([Cargo.toml L17](https://github.com/rsmpi/rsmpi/blob/0c71d34992929239f9ac90343e55ed4a84a69610/mpi-sys/Cargo.toml#L17)) but emits no metadata ([build.rs](https://github.com/rsmpi/rsmpi/blob/0c71d34992929239f9ac90343e55ed4a84a69610/mpi-sys/build.rs)). `mpi/build.rs` *re-probes* with `build_probe_mpi::probe()` to set `cfg(msmpi)` ([build.rs](https://github.com/rsmpi/rsmpi/blob/0c71d34992929239f9ac90343e55ed4a84a69610/build.rs)). | Re-discovery, as quest-rs does today. |
| `pyo3-ffi` → `pyo3` | `pyo3-ffi` (`links = "python"`) serializes its config to `cargo:PYO3_CONFIG`. `pyo3` (pure Rust) declares `links = "pyo3-python"` to "forward build-config from `pyo3-ffi` to avoid downstream crates needing to depend on `pyo3-ffi` directly" ([Cargo.toml L26–L32](https://github.com/PyO3/pyo3/blob/d80549bda2d2844a84a69cc83d915438ffb90276/Cargo.toml#L26-L32); [build.rs L35–L54](https://github.com/PyO3/pyo3/blob/d80549bda2d2844a84a69cc83d915438ffb90276/build.rs#L35-L54)). | Downstream build scripts call `pyo3_build_config::use_pyo3_cfgs()` and `add_libpython_rpath_link_args()`. These read `DEP_PYTHON_PYO3_CONFIG` or `DEP_PYO3_PYTHON_PYO3_CONFIG`; `get()` "requires a direct dependency on at least one of `pyo3` or `pyo3-ffi`" ([lib.rs L43–L149](https://github.com/PyO3/pyo3/blob/d80549bda2d2844a84a69cc83d915438ffb90276/pyo3-build-config/src/lib.rs#L43-L149); [impl_.rs L662–L671](https://github.com/PyO3/pyo3/blob/d80549bda2d2844a84a69cc83d915438ffb90276/pyo3-build-config/src/impl_.rs#L662-L671)). `pyo3`'s own build script also emits the rpath for its tests. |
| `esp-idf-sys` → `-hal` → `-svc` | `esp-idf-sys` (`links = "esp_idf"`) emits cfgs and link args and also `propagate()`s them as metadata ([build.rs L267–L297](https://github.com/esp-rs/esp-idf-hal/blob/78dc26b4ba826524c8441ab0466467a4de94b965/esp-idf-sys/build/build.rs#L267-L297)). `esp-idf-hal` (`links = "esp_idf_hal"`) and `esp-idf-svc` (`links = "esp_idf_svc"`) contain only `embuild::espidf::sysenv::relay()` and `output()` ([hal build.rs](https://github.com/esp-rs/esp-idf-hal/blob/78dc26b4ba826524c8441ab0466467a4de94b965/esp-idf-hal/build.rs); [svc Cargo.toml L13](https://github.com/esp-rs/esp-idf-svc/blob/c8bcc9d77b6760f98b484aea51e6917ec1a2d023/Cargo.toml#L13)). | Final binaries call `sysenv::output()`, which reads the first of `DEP_ESP_IDF_SVC_*`, `DEP_ESP_IDF_HAL_*`, `DEP_ESP_IDF_*` and emits `rustc-cfg` and `rustc-link-arg` ([embuild espidf.rs L887–L961](https://github.com/esp-rs/embuild/blob/7c023c5cdae2ec8f3f2df5464db1d10e6e2a55ae/src/espidf.rs#L887-L961); [build.rs L287–L398](https://github.com/esp-rs/embuild/blob/7c023c5cdae2ec8f3f2df5464db1d10e6e2a55ae/src/build.rs#L287-L398)). This is the closest match to quest-rs: a chain of relays that carries both cfgs and link args. |
| `k8s-openapi` | Pure Rust, `links = "k8s-openapi-0.29.0"`, described in the manifest as a "Dummy value to allow metadata to work". The version is part of the name so that multiple versions can coexist ([Cargo.toml L21–L28](https://github.com/Arnavion/k8s-openapi/blob/943e26b2e96f7051558200203d6cfc84a121c8c0/Cargo.toml#L21-L28)). | Generated `k8s_if_*` macros (F10). The docs note that both the macro and the `DEP_` approach "require your crate to have a direct dependency on the `k8s-openapi` crate". |

## Options for quest-rs

All options keep CMake discovery in `quest-sys`. For runtime paths, every option
except E needs `quest-sys` to also publish its final runtime link options as
metadata, e.g. the already-validated output of `runtime_options(...)` under a key
such as `runtime_link_args` (encoding: see F8).

### Option A: Relay through `quest` (recommended starting point)

- **quest-sys**: add the `runtime_link_args` metadata. Everything else stays.
- **quest**: add `links = "<name>"` to `crates/quest/Cargo.toml`. `build.rs` reads
  `DEP_QUEST_*`, emits `quest_native_mpi` plus `rustc-link-arg` for its own
  tests/examples/benches (replacing the `discover_from_env` inside
  `emit_final_target_runtime_paths`), and re-emits the capability and runtime keys
  as its own `cargo::metadata`.
- **quest-qsvt-cli**: `build.rs` calls one `quest_build` helper under
  `CARGO_FEATURE_NATIVE`. The helper reads `DEP_<quest links>_*`, emits
  `rustc-check-cfg`/`rustc-cfg=quest_native_mpi` and the link args, and does not
  discover. HDF5 runtime paths are unchanged.
- **quest-cfd**: the same helper under `CARGO_FEATURE_QUANTUM`. Only link args are
  needed today. Emitting the cfg is harmless and lets `distributed` code use it later.
- The helper can accept either prefix (`DEP_<quest links>_*`, then `DEP_QUEST_*`),
  as `pyo3-build-config` and `embuild` do. It should fail loudly when neither is
  present, as `pyo3_build_config::get()` does.
- **Pros:** discovery happens once (twice with MPI, inside `quest-sys`).
  Consumers need no QuEST/CMake env watches (F7). Consumer manifests do not
  change. Matches `pyo3` and `esp-idf`. The Cargo team named this
  opt-in-via-helper design as the intended one (F5).
- **Cons:** it bends the documented meaning of `links`, the issue is still open
  upstream ([cargo#3544](https://github.com/rust-lang/cargo/issues/3544)), and
  `pyo3` marks its own use as temporary. Only one package can claim the chosen
  `links` value. Inside the workspace that is fine, but once published, two
  semver-incompatible `quest-rs` versions could no longer share a graph (a
  version-suffixed name, as in `k8s-openapi`, avoids this but makes the env-var
  name unstable). Consumer build scripts now wait for `quest-sys`'s CMake bridge
  build (F3). Their rustc runs already wait for it, so the end-to-end cost should
  be small. Envified names share a prefix: e.g. `links = "quest-rs"` gives
  `DEP_QUEST_RS_*`, which overlaps `quest-sys`'s `DEP_QUEST_*` space, so key names
  must not collide for a crate that sees both. A future crate that depends on
  `quest-qsvt-cli` or `quest-cfd` would need another relay or a direct edge.

### Option B: Direct optional edge to `quest-sys`

- **quest**: no `links`. `build.rs` reads `DEP_QUEST_*` for the cfg and the
  runtime link args (no discovery).
- **quest-qsvt-cli**: add `quest-sys = { workspace = true, optional = true }` and
  `native = ["dep:quest", "dep:quest-sys"]`. `build.rs` uses the same helper on
  `DEP_QUEST_*`.
- **quest-cfd**: same, with `quantum = ["dep:quest", "dep:quest-sys"]`.
- **Pros:** stays within the documented meaning of `links`. Has precedent
  (`tokio-openssl`, `curl`; `pyo3-build-config` and `k8s-openapi` accept a direct
  edge). `quest-sys`'s `links = "QuEST"` already guarantees it is the same
  instance that `quest` uses. Feature unification means it sees the same `mpi`
  feature.
- **Cons:** a dependency edge that no code uses. `unused_crate_dependencies` is
  not enabled in the workspace lints today, but external tools may flag it, and
  each new consumer must remember to add it. Binary crates reach past `quest` to
  the `-sys` layer, so the layering is less clean.

### Option C: Make `mpi` a request that fails if unmet

- **quest-sys**: with `mpi` enabled, fail the build when the native install lacks
  MPI + subcommunicators, instead of silently compiling MPI out.
- **quest / quest-qsvt-cli / quest-cfd**: gate code on `cfg(feature = "mpi")`
  only. `quest_native_mpi` and its check-cfg go away.
- **Pros:** uses only Cargo features and needs no metadata for the cfg.
- **Cons:** `--all-features` and workspace-wide feature sets no longer build
  against a non-MPI QuEST. Today they build and leave the MPI code out. Runtime
  paths still need A or B.

### Option D: Code-level export from `quest` (macro gate / constant)

- **quest**: `#[cfg(all(feature = "mpi", quest_native_mpi))] #[macro_export] macro_rules! if_native_mpi { … }`
  plus the empty twin (F10). Optionally `pub const NATIVE_MPI: bool`.
- **quest-qsvt-cli**: wrap MPI-only items in `quest::if_native_mpi! { … }`. No
  build script for the cfg.
- **quest-cfd**: not needed today.
- **Pros:** no build script or check-cfg for the cfg. Verified to work (E1).
  `k8s-openapi` precedent.
- **Cons:** it gates items and statements, but not file-level
  `#![cfg(...)]`. `quest-qsvt-cli/tests/distributed_application.rs` would have to
  wrap its whole body. A `cfg!` inside the macro body silently evaluates in the
  caller (F10). A constant can't gate imports or items unless `quest`'s MPI API
  exists in every configuration. It carries no runtime paths, so A or B is still
  needed for RUNPATH.

### Option E: Keep re-discovery (status quo)

This is what `rsmpi` does. It is simple and already works. The cost is several
CMake configures per build, a set of env watches in every consumer, and the
chance that the consumers' results drift from the result `quest-sys` actually
built against. Only `quest-sys` checks for drift.

### Not viable

- **Features set by discovery:** impossible (F4/F6).
- **`-Zany-build-script-metadata`:** nightly only, and still needs a relay (F9).
- **Letting `quest-sys` push link args to dependents:** Cargo rejects this by
  design (F5).

## Open questions for the grilling session

1. A or B? Do we accept a non-native `links` key on `quest` (with the
   publishing/uniqueness consequences) to keep consumer manifests clean, or a
   no-code `quest-sys` edge in each consumer?
2. If A: which `links` value (`quest-rs`, a version-suffixed name like
   `k8s-openapi`'s, or something whose envified prefix does not overlap
   `DEP_QUEST_`)?
3. Should `quest` also export a `macro_rules!` gate (D), so that code-only
   consumers never need the cfg, or is the build-script cfg the single source?
4. Should `mpi` stay "use MPI if available" (current behaviour), or become a hard
   request (C)? How much do `--all-features` builds on non-MPI installs matter?
5. Which runtime data crosses the boundary: just RUNPATH directories, or the full
   evaluated `link_options` + RUNPATH list? Which encoding (indexed keys, escaped
   single key)?
6. RUNPATH policy: Cargo maintainers say a dependency "can't safely" pick rpath
   for its dependents (F5). Should the helper keep emitting absolute RUNPATHs
   for every consumer, or should final binaries opt in or out (e.g. an env
   switch) for packaging?
7. Out of scope here but related: can `quest-sys` stop discovering twice when
   MPI is on by deciding which bridges to build inside a single `build_bridge`
   pass?

## Experiments

Toolchain: `cargo 1.102.0-nightly (39eba940b 2026-11-27)`. Throwaway workspace,
not committed. `a` (`links = "alpha"`) emits `rustc-cfg=alpha_cap`,
`cargo::metadata=cap=…`, `runtime_dirs=…` and `rustc-link-arg=-Wl,-rpath,…`.
`b` (pure Rust, `links = "beta"`, depends on `a`) reads `DEP_ALPHA_*`, emits
`beta_cap` and re-emits the metadata. It also defines `if_beta_cap!` under
`#[cfg(beta_cap)]`/`#[cfg(not(beta_cap))]` and `cfg_in_body!() => cfg!(beta_cap)`.
`e` (no `links`) depends on `a` and emits `cargo::metadata`. `c` (binary)
depends on `b` and `e`, and prints the `DEP_*`/`CARGO_DEP_*` variables it sees.

- **E1** (`cargo run -p c`): `b` sees `DEP_ALPHA_CAP=1`. `c` sees only
  `DEP_BETA_CAP=1 DEP_BETA_RUNTIME_DIRS=/opt/alpha/lib`. At runtime
  `cfg(alpha_cap)` is false in `b` and `c`, and `cfg(beta_cap)` is false in `c`.
  `b::A_CAP_VIA_CONST` is true. The macro-gated item compiled in `c`.
  `cfg_in_body!()` gave `false`. `readelf -d target/debug/c` shows no
  RPATH/RUNPATH.
- **E2** (`ALPHA_CAP=0`, watched only by `a`): `a`, `b` and `c` build scripts
  re-ran. `c` saw `DEP_BETA_CAP=0`, and the item gated by `if_beta_cap!`
  disappeared, so its use failed to compile (E0425), as expected.
- **E3**: `e`'s `cargo::metadata` did not reach `c` on stable semantics, and Cargo
  printed no warning.
- **E4**: a package with `links` and no build script: "package specifies that it
  links to `delta` but does not have a custom build script".
- **E5** (`-Zany-build-script-metadata`): `c` saw `CARGO_DEP_B_*`,
  `CARGO_DEP_E_NOLINKS_KEY=hello` and `DEP_BETA_*`, but no `CARGO_DEP_A_*`
  and no `DEP_ALPHA_*`.

## Sources

Cargo documentation
- Build scripts (links, metadata, rustc-cfg, rustc-check-cfg, rustc-link-arg/-lib/-search, overrides, -sys packages): https://doc.rust-lang.org/cargo/reference/build-scripts.html
- Build script examples (conditional compilation, using another sys crate): https://doc.rust-lang.org/cargo/reference/build-script-examples.html
- Environment variables (DEP_, CARGO_MANIFEST_LINKS, dynamic library paths): https://doc.rust-lang.org/cargo/reference/environment-variables.html
- Features (unification, additivity): https://doc.rust-lang.org/cargo/reference/features.html
- Unstable: any build script metadata: https://doc.rust-lang.org/nightly/cargo/reference/unstable.html#any-build-script-metadata
- rustc check-cfg, Cargo specifics: https://doc.rust-lang.org/rustc/check-cfg/cargo-specifics.html

Cargo source (commit `1534fbf1839759ad4d3dd23829b77f6d34b98dce`)
- https://github.com/rust-lang/cargo/blob/1534fbf1839759ad4d3dd23829b77f6d34b98dce/src/compiler/unit_dependencies.rs
- https://github.com/rust-lang/cargo/blob/1534fbf1839759ad4d3dd23829b77f6d34b98dce/src/compiler/custom_build.rs
- https://github.com/rust-lang/cargo/blob/1534fbf1839759ad4d3dd23829b77f6d34b98dce/src/compiler/mod.rs
- https://github.com/rust-lang/cargo/blob/1534fbf1839759ad4d3dd23829b77f6d34b98dce/src/compiler/links.rs

Cargo issues and PRs
- cargo#3544, DEP_FOO_KEY-like system without links: https://github.com/rust-lang/cargo/issues/3544
- cargo#16436, any build script metadata (merged): https://github.com/rust-lang/cargo/pull/16436
- cargo#9554, rustc-link-arg does not propagate transitively (closed after FCP): https://github.com/rust-lang/cargo/issues/9554
- cargo#9641, duplicate of #9554 (esp-idf workaround): https://github.com/rust-lang/cargo/issues/9641
- cargo#5920, uniqueness without links: https://github.com/rust-lang/cargo/issues/5920

Ecosystem source
- rust-openssl @ `429c352`: https://github.com/sfackler/rust-openssl/blob/429c352bd1d2c585488a3657dcb66cb83dba0a9a/openssl-sys/build/main.rs, https://github.com/sfackler/rust-openssl/blob/429c352bd1d2c585488a3657dcb66cb83dba0a9a/openssl/build.rs
- tokio-openssl @ `70edf38`: https://github.com/tokio-rs/tokio-openssl/blob/70edf385ad3a2f4efe58fa6077a511da7379c0d0/build.rs
- curl-rust @ `2fb602b`: https://github.com/alexcrichton/curl-rust/blob/2fb602bb1d3a34ded4548cbe8a7c7202b1ab4ba2/build.rs, https://github.com/alexcrichton/curl-rust/blob/2fb602bb1d3a34ded4548cbe8a7c7202b1ab4ba2/curl-sys/build.rs
- git2-rs @ `6060743`: https://github.com/rust-lang/git2-rs/blob/6060743ca55617670fa27d4f407310287b748f06/libgit2-sys/build.rs, https://github.com/rust-lang/git2-rs/blob/6060743ca55617670fa27d4f407310287b748f06/libgit2-sys/lib.rs
- rsmpi @ `0c71d34` (same as published mpi 0.8.2 / mpi-sys 0.2.4 build scripts): https://github.com/rsmpi/rsmpi/blob/0c71d34992929239f9ac90343e55ed4a84a69610/build.rs, https://github.com/rsmpi/rsmpi/blob/0c71d34992929239f9ac90343e55ed4a84a69610/mpi-sys/build.rs
- PyO3 @ `d80549b`: https://github.com/PyO3/pyo3/blob/d80549bda2d2844a84a69cc83d915438ffb90276/Cargo.toml, https://github.com/PyO3/pyo3/blob/d80549bda2d2844a84a69cc83d915438ffb90276/build.rs, https://github.com/PyO3/pyo3/blob/d80549bda2d2844a84a69cc83d915438ffb90276/pyo3-build-config/src/lib.rs, https://github.com/PyO3/pyo3/blob/d80549bda2d2844a84a69cc83d915438ffb90276/pyo3-build-config/src/impl_.rs
- esp-idf-hal monorepo @ `78dc26b`: https://github.com/esp-rs/esp-idf-hal/blob/78dc26b4ba826524c8441ab0466467a4de94b965/esp-idf-sys/build/build.rs, https://github.com/esp-rs/esp-idf-hal/blob/78dc26b4ba826524c8441ab0466467a4de94b965/esp-idf-hal/build.rs; esp-idf-svc @ `c8bcc9d`: https://github.com/esp-rs/esp-idf-svc/blob/c8bcc9d77b6760f98b484aea51e6917ec1a2d023/build.rs
- embuild @ `7c023c5`: https://github.com/esp-rs/embuild/blob/7c023c5cdae2ec8f3f2df5464db1d10e6e2a55ae/src/espidf.rs, https://github.com/esp-rs/embuild/blob/7c023c5cdae2ec8f3f2df5464db1d10e6e2a55ae/src/build.rs
- k8s-openapi @ `943e26b` and docs: https://github.com/Arnavion/k8s-openapi/blob/943e26b2e96f7051558200203d6cfc84a121c8c0/Cargo.toml, https://docs.rs/k8s-openapi/latest/k8s_openapi/

Local code (this repository at `e5d53e6`): `crates/quest-sys/build.rs`,
`crates/quest/build.rs`, `crates/quest-qsvt-cli/build.rs`,
`crates/quest-cfd/build.rs`, `crates/quest-build/src/{lib.rs,package.rs,context.rs,probe.rs}`.
