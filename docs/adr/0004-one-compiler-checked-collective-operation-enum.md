# One compiler-checked enum names every collective operation

Every collective step names its operation with a variant of one enum in the collective step's crate. The enum covers the operations of `quest`, `quest-cfd` and `quest-qsvt-cli`. The handshake compares the variant, so the compiler guarantees that no two operations share an identity, and an abort's log line prints the variant's name. Every rank must run a build of the same source revision, so the enum's encoding only needs to be stable within one revision. We chose compile-time checking over locality: adding an operation in `quest-cfd` or the CLI edits the step's crate, which then lists operations of crates that depend on it.

Under [ADR 0042](0042-scope-each-distributed-job-to-one-rank-group.md)
the enum stays private to `quest`. Give each solver stage a distinct
identity. Callers request the stage and supply its inputs. The runtime
selects the variant.

## Considered Options

- **An explicit name string declared where each operation lives**, with the handshake comparing a compile-time hash. This keeps each name local, but uniqueness rests on naming convention and a 64-bit hash.
- **A registry per crate**, with a crate word in the handshake and a uniqueness test in each crate. Uniqueness is checked by a test, not by the compiler.
- **Hand-numbered tags**, as before, spread across about a dozen files with no registry.

Decided in [Collective step: responsibilities, adapters and abort contract](https://github.com/eessmann/quest-rs/issues/5).
