# Dependents read a capability relay through quest's links key and never rediscover

Only `quest-sys` discovers installed QuEST through CMake. It publishes its capabilities (MPI, subcommunicators) and its already-validated runtime link arguments as Cargo metadata. `quest` declares `links = "quest-rs"`, although it links no native library, so that its build script can relay that metadata to its own dependents. Cargo passes metadata only to immediate dependents, `rustc-cfg` only to the emitting package, and `rustc-link-arg` only to the emitting package's own final targets. So a crate that needs `quest_native_mpi` or the RUNPATHs calls one quest-build helper from its own build script. The helper reads `DEP_QUEST_RS_*`, then `DEP_QUEST_*`, and emits the check-cfg, the cfg and the link arguments. It never discovers, so every dependent sees exactly the package that `quest-sys` built against, and a workspace MPI build runs CMake discovery twice (both inside `quest-sys`) instead of up to five times.

A build script with neither prefix fails and says to add a direct dependency on `quest`. There is no discovery fallback. A consumer that reaches `quest` only through a wrapper crate, like the `wrapped` installed-consumer fixture, adds that direct edge, as pyo3 requires of its consumers.

## Considered Options

- **An optional `quest-sys` edge in each consumer** (tokio-openssl and curl do this with openssl-sys). It keeps the documented meaning of `links`, but every consumer gains a dependency that no code uses and reaches past `quest` to the FFI layer, which ADR-0010 keeps to native FFI only.
- **Rediscovery in every final target** (rsmpi's `mpi` crate does this, and so did quest-rs). Each discovery is a CMake configure plus an ABI compile, every consumer needs its own environment watches, and only `quest-sys` checks that the result matches what it built against.
- **A discovery fallback when no metadata is present.** It would keep wrapped consumers working unchanged, but it gives the same fact two paths that can disagree.
- **A hard `mpi` request or an exported `macro_rules!` gate.** The first breaks `--all-features` builds against a non-MPI QuEST; the second is a second way to read the same fact and cannot carry runtime paths.

## Consequences

- Only one package in a build graph can claim `links = "quest-rs"`, so two semver-incompatible `quest-rs` versions cannot share one graph. `quest-sys`'s `links = "QuEST"` already rules out two native builds.
- Dependents' build scripts wait for `quest-sys`'s bridge build. Their rustc runs already waited for it.
- Cargo re-runs a dependent's build script when the upstream metadata changes, so dependents need no QuEST or CMake environment watches.
- The runtime link arguments travel as one shell-quoted value, because Cargo trims trailing whitespace from metadata values and arguments may contain spaces.

Facts from [Propagating a native capability cfg beyond immediate dependents of quest-sys](https://github.com/eessmann/quest-rs/issues/17). Decided in [quest-build consumer products: go/no-go and which products](https://github.com/eessmann/quest-rs/issues/18).
