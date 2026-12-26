# `QuEST` for Rust

A Rust workspace for `QuEST` 4.3: environment-bound simulation resources, a pure
circuit DAG and compiler, and an OpenQASM-style circuit macro. The facade package
is **`quest-rs`**, with Rust library name **`quest`**.

| Crate | Purpose |
| --- | --- |
| `crates/runtime/quest` | Typed runtime, faer snapshots, native preparation and execution |
| `crates/runtime/quest-sys` | Audited CXX bridge and native RAII resources |
| `crates/compiler/quest-language` | Checked semantics, exact angles, effects, SSA and immutable quantum payloads |
| `crates/compiler/quest-compile` | Optimization, specialization, portable lowering and compiled artifacts |
| `crates/compiler/quest-compile` | Public program API over the semantic core and compiler |
| `crates/compiler/quest-synthesis` | Bounded Rust Clifford+T candidate generation; independent certificates belong to `quest-math` |
| `crates/compiler/quest-macros` | Rust token-tree frontend, without native dependencies |
| `crates/runtime/quest-build` | Installed `CMake` target discovery, bridge compilation and final-executable linking |
| `crates/tooling/xtask` | Binding generation and independent native consumer checks |

## Build

The workspace uses rolling `nightly` with rustfmt and Clippy. Install `QuEST`
**4.3.x**, binary64 precision, deprecated APIs disabled, plus `CMake` and a C++20
compiler. Native recipes target Linux GNU and `aarch64/x86_64` Darwin; each
architecture needs its own build and runtime validation.
Pure circuit and macro builds need neither `QuEST` nor libclang nor external BLAS.

```sh
export QUEST_ROOT=/path/to/installed/quest
cargo build -p quest-rs --locked
cargo run --locked --example minimal
```

Building the entire workspace also selects the QSVT application and its serial
HDF5 support. Select serial HDF5 through pkg-config or `HDF5_DIR`, then use
`cargo build --workspace --locked`. The facade itself does not require HDF5.

The installed package must export `QuEST::QuEST` and resolve its own runtime
dependencies. `CMake` compiles the static CXX bridge against that target.
`QUEST_ROOT` selects the exact installation prefix; `CMAKE_PREFIX_PATH` supports conventional package discovery. Local native
installs with external CUDA/cuQuantum or MPI libraries can use `CMake`'s
`CMAKE_INSTALL_RPATH_USE_LINK_PATH=ON` option, provided `QuEST`'s RPATH helper
honors it. Cargo does not repair or bundle native installations.

The development helper emits absolute runtime paths for directly linked libraries:
`DT_RUNPATH` on Linux and `LC_RPATH` on Darwin. Cross compilation, Windows and
relocatable application bundles remain unsupported. The old `QUEST_NATIVE_CONFIG` JSON record
and `QUEST_RUNTIME_LIBRARY_PATH` workflow are removed; unset those variables and
select the installed package normally.

See the [workspace setup](../../../README.md#build) for the Nix development shell or
the [Grace Hopper guide](../../../docs/grace-hopper.md) for manual/Spack dependencies,
including the matching Rust linker and GPU checks.

Cargo does not propagate a library build script's linker arguments into an
arbitrarily distant executable. Every package with final executables that use
this runtime, including through a wrapper library, must depend on `quest`
directly and read its capability relay; it never discovers `QuEST` again:

```toml
[dependencies]
quest = { package = "quest-rs", version = "0.1" }

[build-dependencies]
quest-build = "0.1"
```

```rust,ignore
// build.rs -- the package and runtime paths quest-sys built against
fn main() -> Result<(), quest_build::BuildError> {
    quest_build::emit_native_capabilities()
}
```

## Runtime

```rust,no_run
use quest::{Environment, QubitCount};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let snapshot = {
        let env = Environment::builder().build()?;
        let mut register = env.state_vector(QubitCount::new(2)?)?;
        register.h(0)?;
        register.cx(0, 1)?;
        register.snapshot()? // owned faer::Mat<Complex64>
    }; // register is destroyed, then env finalizes the native runtime
    println!("{:?}", snapshot); // independent of the environment lifetime
    Ok(())
}
```

`Environment` uniquely owns a runtime whose native initialization may be entered
only once per process. It is restricted to its creating thread. Registers and
prepared programs borrow it and cannot cross threads. Scope exit,
including an early `?` return, destroys borrowing resources before `Environment`
automatically finalizes the native runtime. There is no high-level explicit
shutdown method and no restart: `QuEST` may own an MPI world that cannot be
initialized again after finalization. Configuration validation before native
initialization does not consume the single attempt.

`Drop` never panics. If safe finalization is prevented or native cleanup fails,
`QuEST` is permanently retired while the process continues. All later native
operations and initialization attempts are rejected, and storage that cannot
safely be destroyed is retained until process exit. Direct `quest-sys` calls
retain the same lifecycle and owner-thread admission checks. Abort, forced
termination, or deliberately forgetting the environment can prevent RAII cleanup.

Native matrix and channel caches inside prepared programs belong to the runtime.
Independent Rust `NumericalOperator` payloads and owned faer snapshots do not
borrow the environment and remain usable after its scope ends.

The default environment explicitly selects CPU execution without native
multithreading. GPU and native multithreading are explicit builder choices.
This local `Environment` does not admit distributed execution. The optional
`quest::collective` API owns distributed resources through a caller-owned rsmpi
runtime and borrowed communicators; see the MPI section below.
`MemoryBudget` bounds admission using conservative host, device and scratch
estimates; allocator or native failures remain possible. Exported snapshots leave
that accounting when returned and belong to the caller.

## OpenQASM-style Rust macro

```rust,no_run
use quest::{Environment, QubitCount, RunInputs, circuit};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let bell = circuit! {
        qubit[2] q;
        output bit[2] c;
        h q[0];
        cx q[0], q[1];
        c[0] = measure q[0];
        c[1] = measure q[1];
    }?;
    let env = Environment::builder().build()?;
    let mut prepared = env.prepare(bell.verify()?.compile()?)?;
    let mut state = env.state_vector(QubitCount::new(2)?)?;
    let result = prepared.run(&mut state, &RunInputs::default())?;
    println!("{:?}", result.outputs);
    Ok(())
}
```

The primary macro shares the documented `OpenQASM` 3.1 simulator profile with the
text frontend in `quest_compile::qasm`. It supports typed classical control, user gates,
nonrecursive subroutines, signed controls, integer powers and once-evaluated
`${rust_expression}` captures. Pure consumers use `quest-compile`; its default
`macros` feature reexports `circuit!`. Optional `codespan-reporting` and `serde`
render or serialize shared owned diagnostics. Macro expansion emits a checked reusable
template; captures run once in source order. Typed `${Angle::pi(1, 4)?}` captures
retain exact angles alongside ordinary floating captures.
See [the circuit profile](https://github.com/eessmann/quest-rs/blob/main/crates/compiler/quest-compile/README.md) for supported syntax.

## Circuit semantics

Builder, macro and text frontends enter one checked representation. The typed
`ProgramBuilder` supports inputs/outputs, arrays and references, definitions,
calls, signed controls, adjoints, powers, measurement/reset and immutable
matrix/oracle insertion. `QuantumRegion` is a finite compiler capability; import
it with `Program::from_region` to use the same public execution lifecycle.

```text
construct -> Program<Constructed> -> verify -> Program<Verified>
          -> specialize (optional) -> compile -> Program<Executable>
          -> Environment::prepare -> PreparedProgram -> run -> RunOutput
```

Native arbitrary-angle simulation is the default. Discrete synthesis is an
explicit cold operation. Exact rational and affine angles, ordinary floats and
runtime expressions remain distinct; no float is inferred to be exact π.
Binding obligations survive cancellation. Checked exact-unitary capabilities
permit adjoints and controls. Global phase is preserved: `Rz(2*pi)` is `-I`.
Numerically admitted matrices never gain exact-unitary privileges.

Numerical operators own immutable faer matrices. Their semantics are `A|psi>` or
`A rho A†`; approximate unitarity evidence does not grant an exact inverse.
Products and residuals request `Par::Seq`. Numerical fusion may change rounding;
no cross-platform bitwise or certified approximation guarantee is implied.
Gate buffers are packed row-major; density state storage is column-major;
rectangular view adapters preserve logical values, including conjugation.

Preparation resolves static gate operands and parameters once and builds native
caches transactionally. Before a run, `QuEST` checks the register, deployment,
ambient rounding, underflow and native numerical policy. The interpreter
checks every input name and type. A rejection leaves the register unchanged.

After admission, any failed run leaves the register indeterminate, including
a failure to fit the interpreter limits. A callback panic that unwinds
through an admitted run propagates unchanged and leaves the register
indeterminate. While MPI is live, any panic aborts the job.
Reads, copies, edits, gates, measurements and further runs return
`Error::IndeterminateRegister`.
Shape and deployment remain available. Restore a known state with a
successful `init_zero()`, `init_plus()` or `init_pure(&amplitudes)`.
For debugging, `register.accept_indeterminate_state()` explicitly allows
reuse of the unspecified state. MPI still rejects classical failures during
preparation and aborts the job on native failures after the commit point.

[Native QSVT](../../../docs/book/src/qsvt-runtime.md) follows the same register
rule for transforms, prepared sources, gate streams and conditioning.
`qsvt::Error::Execution` records the failed stage and `completed_stages`.
Zero retained mass rejects conditioning and preserves the postselected state.

`sample_zeroed(shots, seeds, inputs)` admits inputs before seeding and
returns one ordinary `RunOutput` per shot. A failed run returns no outputs
or measurement results, and a failed batch returns no shots. Sampling uses explicit
1–16 seeds for `QuEST`'s process-wide RNG and initializes a fresh zero state on every
shot. The first batch retains a 4096-byte native RNG allowance in the environment
budget; transient seed copies are charged separately. Direct `quest-sys` calls
are outside facade memory accounting. Channels require density registers; reset uses trajectories on statevectors
and a complete channel on density matrices.

Every facade `Error` produces an owned shared diagnostic through `Error::report()`.
Structured runtime reports retain the typed program/block/instruction occurrence,
interpreter call frames, and immutable source snapshots after the prepared
plan and environment are dropped. Errors and successful outputs expose
`completed_measurements` and `completed_resets`, each counted per qubit.
A reset's internal measurement is excluded. The first classical failure
and the order of measurements and resets relative to it are preserved.
The state after failure carries no guarantee about which gates ran. Inline macro code without a
text snapshot uses its compiler file, line, and column as a location note. Enable
`codespan-reporting` to render validated text labels and `serde` to serialize the
same diagnostic data.

## Validation and generation

```sh
cargo nextest run --workspace --locked
cargo test --doc --workspace --locked
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo run --locked -p xtask -- generate-quest-bindings --check
cargo run --locked -p xtask -- check-native-consumers
cargo test --locked -p quest-compile --no-default-features
```

Binding generation additionally requires libclang. Set `LIBCLANG_PATH` if needed;
the generator obtains a coherent compiler include search rather than mixing C++
standard libraries. Edit its templates and adapter registry, then regenerate the
artifacts together. Native tests are serialized in Nextest; lifecycle regressions
use subprocesses where ordinary Cargo's in-process test harness needs isolation.

The [guide](../../../docs/book/src/index.md) documents text import/export, structured
execution, optional certified synthesis/ZX workers, and their validation
boundaries. The [contributor guide](../../../CONTRIBUTING.md) covers development;
the [verification index](../../../docs/verification/README.md) records tested
configurations and results.

For parameter sweeps, `prepare_with_library` and `prepare_coherent_with_library`
borrow a bounded `quest::preparation::GateRecipeLibrary`. Each rank can keep
its own entries. Both owner types expose `preparation_report()`. Add
`library.retained_bytes()` once to the owner charges. If the library may
drop first, save the observer returned by `library.storage()` after
preparation. Its `retained_bytes()` tracks the shared storage that
survives the library. The
[parameter sweep guide](../../../docs/book/src/prepared-reuse.md) shows
how to choose limits and interpret counts.

Preparation builds each reachable shared `OracleFragment` body once. Direct
payloads and oracle bodies use the same matrix pool within one prepared owner.
Each signed descriptor identifies retained matrix storage, exact numerical
evidence and an ordered control profile. Every use supplies its own wire mapping
and selects the forward or adjoint direction.

An individually validated dense non-diagonal unitary passes its control states
to `QuEST` at dispatch. All its signed descriptors can use one native forward
and adjoint pair. General, diagonal and scalar operators embed the controls
in the matrix entries and need a pair for each profile. Equal entries in
separate storage, different evidence and separate owners each require
independent pairs. Preparation checks the numerical policy and dimensions
on every request.

Both local and collective prepared programs expose `prepared_matrix_variants()`
for the descriptor count and `prepared_matrix_pairs()` for the physical pair
count. Local programs also expose `prepared_oracle_matrix_variants()` for the
subset of descriptors used by reachable oracle bodies. Both expose
`prepared_oracle_bodies()` for the number of shared bodies.

These caches preserve the existing environment borrow, thread confinement,
numerical configuration snapshot, and transactional native preparation. Coherent
oracle execution supports both state vectors and density matrices. The retained
oracle path reuses its Rust matrix and operand buffers. The general structured
interpreter and existing C++ bridge keep their own documented allocation behavior.

## Collective MPI ownership and execution

`quest::collective` always compiles its step core: `Environment` runs
context-generic step bodies through the identity adapter, so they build and test
without MPI. The MPI owners compile only with Cargo feature `mpi` and an
installed `QuEST::QuEST` target configured with both MPI and SUBCOMM. Default
facade and pure compiler builds do not depend on rsmpi or its bindgen/libclang
build chain. A Cargo feature selects the optional dependency; checked native
configuration controls whether the MPI API exists.

Use `quest::collective::MpiRuntime::initialize()` to own rsmpi's `Universe` with
mandatory `MPI_THREAD_MULTIPLE` on every rank; it also installs the panic hook.
Borrow a world communicator (or split a subgroup), then call
`CollectiveEnvironment::builder(&communicator).build()`. The builder supports
named GPU/multithreading opt-ins, a per-rank memory budget and a
`NodePlacement` (ranks per node and a node budget) that every node-peak
admission reads. Set `MPICC` to the absolute wrapper for the same installed MPI
implementation; the build compares actual loaded library identity, ABI layouts
and version against the selected `QuEST::QuEST` target before accepting that
pairing. The development MPICH installation additionally needs
`MPICH_CC=/usr/bin/gcc` because its saved `gcc-13` executable is absent.

### Collective steps

Every collective operation is one closure-scoped step:
`context.step(Operation, &[resources], |step| { …; step.commit(admitted, |admitted, effect| …) })`.
Admission ends phases with `agree` or `agree_max`, records common inputs with
`require_equal`, and moves admission data in `exchange`. Only `commit` makes the
token the closure must return, and the step cannot leave its closure.

- Before the commit point, a failure on any rank is a rejection on every rank:
  that rank gets its own error, its peers a `Rejection` naming the operation and
  sequence number, and the communicator stays usable for the next step.
- After the commit point, the native effect runs. A failure there, a panic
  anywhere, a mismatched handshake, a different phase structure, or a step
  opened during another step's admission aborts the job with one line:
  `quest: job abort on rank R in Op #seq: cause`.
- Dropping an environment, communicator or runtime is itself a step, so an
  early drop on one rank aborts instead of hanging its peers.

Every rank in one subgroup opens steps in matching order. Each communicator owns
its sequence counter, and children from `duplicate`, `split` or
`split_power_of_two` start their own. Application messages through
`MpiThreadView` are outside any step and remain the application's to order.

`state_vector`, `prepare_coherent`, and `PreparedCoherentProgram::run` share the
local facade's resource accounting and execution implementation. Preparation
compares complete canonical semantic bytes, including all complex matrix entries,
ordered targets, signed controls, phases, nested oracle bodies and adjoints.
Different subgroups can execute independent coherent schedules. Measurement,
noise, reset, runtime inputs, dynamic control and distributed solve are rejected
by this coherent collective interface. It accepts `Program<Executable>` and
returns `RunOutput`.

`CollectiveRegister::init_pure_from_root` broadcasts admitted input storage from
one subgroup root. `probability`, `total_probability`, and the unnormalized
`project` operation support scalar postselection accounting without a full-state
gather. Native registers/prepared programs borrow their environment, which borrows
the communicator, which borrows the MPI universe. Drop resources first, then the
`QuEST` owner; application MPI remains usable until its universe is dropped.

### Communicators, views and lanes

A communicator owns separate `QuEST`, coordination, transport and application
contexts. `split(Some(color), key)` permits any positive group size;
`split(None, key)` excludes a rank. `split_power_of_two(size)` creates equal
consecutive groups. All owners stay on the initializing thread. `threaded()`
lends a `Send + Sync` message view for scoped workers, with bounded byte
send/receive/send-receive, portable tags `0..=32767`, rsmpi typed buffers and
pure status snapshots. Views cannot free communicators or finalize MPI. No owning
rsmpi communicator can escape the universe lifetime through this API.

`MpiCollectiveLane` exists only inside a step's `exchange` or native effect.
`send_receive_bytes_chunked` accepts logical byte slices larger than `i32::MAX`
and exchanges frames bounded by that native count; peers must select each other,
tags must match, and each send length must equal the peer's receive length.
`broadcast_bytes` aborts when ranks disagree on the root or the length.

The explicit `mpi_large_count` example allocates and touches one logical buffer
per rank, verifies every rank/offset-dependent byte in both directions inside one
step, and writes per-rank JSON receipts. For example, after building with
`cargo rustc -p quest-rs --features mpi --example mpi_large_count -- -C opt-level=2`,
run the executable with `2147483664 "$RECEIPTS" --require-multihost` under a
bounded two-node MPI supervisor with one rank per node. This crosses the real
`i32::MAX` boundary with a 17-byte tail. The Linux probe enforces an 8 GiB
address-space cap and admits the allocation collectively. It verifies byte
transport, not matching-kernel performance or beyond-memory capacity.

`Register::environment()` now returns a read-only `EnvironmentView` exposing
capabilities, memory budget and current allocation, shared by both owner kinds.
Call allocation/preparation methods on the actual owner rather than through a
register's accessor. There is no `Deref` conversion between collective and local
owners and no explicit shutdown operation.

Collective preparation also checks canonical cache-sharing relationships: equal
values assembled with different sharing graphs can require different native
allocation schedules. First-occurrence indices describe those relationships;
raw memory addresses never cross ranks. Such a schedule mismatch is rejected
before materialization, even when the numerical operations are otherwise equal.

The Linux [sparse matching experiment](examples/sparse_capacity/README.md) creates
input shards directly and records construction, persistence, loading and repeated
CPU/MPI execution. Its explicit `--scaling` mode accepts observed unlimited
process limits while retaining finite managed budgets; those receipts never claim
whole-node capacity acceptance.
