# Bounded beam search and crate domains, 2026-12-24

Measured [local and bounded worker beam searches](../../crates/quest-compile/benches/compiler/beam.rs)
and [CPU terminal searches](../../crates/quest-compile/benches/compiler/terminal.rs)
at `e76667473da145796f51a376096f98f1609460d6` (branch `ticket/95-measure`,
based on `integration/spec-87` @ `da69625`).

This record follows [ADR 0023](../adr/0023-schedule-bounded-beam-search-and-organize-crate-domains.md)
and the [domain import migration guide](../domain-import-migration.md). It
separates local-only search work from Linux external worker process overhead
and repeats the terminal suite from the
[2026-12-23 optimizer publication record](2026-12-23-optimizer-publication.md)
to confirm no regression after the beam scheduling and module migrations.

## Workload checks

Before timing each case, the benchmark checked the selected claim, output
snapshot identity, request trace, selected step count, output instruction
count, budget work, peak bytes, retained bytes, and zero leaked retained bytes
after dropping the outcome. The
[independent scalar evaluator](../../crates/quest-compile/tests/differential/reference.rs)
compared every complex amplitude across every basis input with absolute
tolerance 10⁻¹².

### Local beam cases (`compiler/beam_local_*`)

Local searches invoke `Optimizer::from_region(...).search(beam)` without a
worker client. Under `--all-features`, the benchmark also verifies
`worker_requests() == 0` and an empty `worker_trace()`.

- `compiler/beam_local_windows_7`: seven-instruction one-qubit Clifford circuit
  (`H; X; H; barrier; H; Z; H`) under `CostProfile::CliffordTV2`,
  `ApproximationMode::Disabled`, and `BeamOptions::new(1, 1, 32, 4)`.
- `compiler/beam_local_cancel_11`: eleven-instruction one-qubit Clifford
  circuit (`H; H; S; Sdg; H; X; H; barrier; H; Z; H`) under `CliffordTV2`,
  `ApproximationMode::Disabled`, and `BeamOptions::new(1, 1, 32, 4)`.
- `compiler/beam_local_native_pair`: `H` followed by `X` under
  `CostProfile::NativeV2(NativeWeights::default())`,
  `ApproximationMode::Disabled`, and `BeamOptions::default()`.

### Worker-enabled beam cases (`compiler/beam_worker_*`)

All three worker cases run the exact same seven-instruction circuit as
`compiler/beam_local_windows_7` under `CliffordTV2`,
`ApproximationMode::Disabled`, `BeamOptions::new(1, 1, 32, cap)`, seed `5`,
`certified::Limits { bytes: 8 * 1024 * 1024, ..Default::default() }`, and the
real release `quest-optimizer-worker` binary built with `--all-features`
(enabling both `zx` and `mitm`).

| Case | Cap | Ordered request trace `(family, seed, window, disposition)` |
| --- | ---: | --- |
| `beam_worker_cap_1` | 1 | `(ZxOrdinary, 5, (0, 3), AdmittedImproved)` |
| `beam_worker_cap_2` | 2 | `(ZxOrdinary, 5, (0, 3), AdmittedImproved)`, `(ExactMitm, 6, (0, 3), AdmittedNotImproved)` |
| `beam_worker_cap_4` | 4 | `(ZxOrdinary, 5, (0, 3), AdmittedImproved)`, `(ExactMitm, 6, (0, 3), AdmittedNotImproved)`, `(ZxOrdinary, 7, (4, 7), AdmittedNotImproved)`, `(ExactMitm, 8, (4, 7), AdmittedNotImproved)` |

All three worker cases stopped with `StopReason::WorkerLimit`, reported
`PassClaim::ExactReplayed` with one retained winning `ExactRegionCertificate`,
and reduced the circuit from 7 to 5 instructions (`H; X; H` replaced by `Z`).
The `ExactMitm` turn on `(0, 3)` and both turns on `(4, 7)` remained visible
in the ordered trace as `AdmittedNotImproved` while keeping only the winning
ancestor certificate in `exact_regions()`.

## Measurements

Criterion 0.8.2 used 40 samples per case, a one-second warm-up, and a
three-second measurement target pinned to logical CPU 5 (`/usr/bin/taskset -c 5`).
Slope estimates and 95% confidence intervals are reported directly.

### Local beam search (`--all-features`)

| Case | Estimate (µs) | 95% CI (µs) | Claim | Out ops | Max error | Work | Peak bytes | Retained bytes | Outliers (40) |
| --- | ---: | ---: | --- | ---: | ---: | ---: | ---: | ---: | --- |
| `beam_local_windows_7` | 29.500 | 29.428–29.580 | `Unchanged` | 7 | 0 | 45,008 | 191,248 | 7,296 | 1 high severe |
| `beam_local_cancel_11` | 47.740 | 47.538–48.013 | `ExactAlgebra` | 7 | 1.11 × 10⁻¹⁶ | 54,634 | 228,968 | 9,792 | 1 high mild, 2 high severe |
| `beam_local_native_pair` | 17.156 | 17.040–17.304 | `NumericalRounding` | 1 | 1.11 × 10⁻¹⁶ | 3,285 | 151,400 | 3,672 | 2 high severe |

With default features (`workers` disabled), the exact same local cases reported
identical work and max error with slightly smaller `BeamReport` storage:
`beam_local_windows_7` peak 190,232 / retained 7,048 bytes,
`beam_local_cancel_11` peak 227,696 / retained 9,544 bytes, and
`beam_local_native_pair` peak 150,896 / retained 3,424 bytes.

Note: Criterion printed a comparison against an earlier unpinned probe from
the same session for `beam_local_windows_7` (+7.07%) and `beam_local_cancel_11`
(+3.39%); that earlier run was an ad-hoc pre-commit check without CPU pinning,
not a historical baseline.

### Bounded worker beam search (`--all-features`, Linux)

| Case | Estimate (ms) | 95% CI (ms) | Requests | Claim | Out ops | Max error | Work | Peak bytes | Retained bytes | Outliers (40) |
| --- | ---: | ---: | ---: | --- | ---: | ---: | ---: | ---: | ---: | --- |
| `beam_worker_cap_1` | 3.3461 | 3.2466–3.5152 | 1 | `ExactReplayed` | 5 | 1.11 × 10⁻¹⁶ | 1,050,859 | 8,592,368 | 8,399,024 | 1 low mild, 1 high severe |
| `beam_worker_cap_2` | 9.3365 | 9.1776–9.4972 | 2 | `ExactReplayed` | 5 | 1.11 × 10⁻¹⁶ | 2,056,710 | 16,993,152 | 8,402,224 | 0 |
| `beam_worker_cap_4` | 18.973 | 18.647–19.288 | 4 | `ExactReplayed` | 5 | 1.11 × 10⁻¹⁶ | 4,069,188 | 33,795,936 | 8,408,624 | 0 |

### Terminal search comparison (default features vs `b1d4189`)

| Case | 2026-12-23 (µs) | 2026-12-24 (µs) | 95% CI (µs) | Δ estimate | Max error | Work | Peak bytes | Retained bytes | Outliers (40) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| `terminal_aliased_31` | 80.040 | 76.091 | 75.784–76.494 | −4.94% | 0 | 28,534 | 154,640 | 9,872 | 1 high mild, 1 high severe |
| `terminal_separate_31` | 84.035 | 82.125 | 81.844–82.444 | −2.27% | 0 | 29,558 | 202,160 | 9,872 | 1 high mild, 2 high severe |
| `terminal_accepted_pair` | 5.7521 | 5.5912 | 5.5540–5.6275 | −2.80% | 1.11 × 10⁻¹⁶ | 1,386 | 21,776 | 2,184 | 0 |
| `terminal_rejected_pair` | 5.2612 | 5.2487 | 5.2151–5.2874 | −0.24% | 0 | 1,373 | 21,776 | 1,688 | 1 high mild |
| `terminal_competing_60` | 435.13 | 427.37 | 424.74–430.10 | −1.78% | 9.80 × 10⁻¹⁶ | 243,308 | 320,200 | 18,272 | 0 |

Work, peak bytes, retained bytes, and max error match the 2026-12-23 record
exactly on all five terminal cases, and no regression was observed.

## Process overhead vs local work analysis

Comparing `beam_local_windows_7` against the three worker caps on the exact
same seven-instruction circuit isolates external process cost from local beam
work:

- **Local-only search** completes in **29.500 µs** with 45,008 work units,
  191,248 peak bytes, and zero trace allocation.
- **First worker turn (`ZxOrdinary` `(0, 3)`)** raises latency to
  **3.3461 ms** (~113× local), work by +1,005,851 units, and peak bytes by
  +8.40 MiB (dominated by the 8 MiB `certified::Limits` reservation for the
  dispatched proposal and proof).
- **Second worker turn (`ExactMitm` `(0, 3)`)** adds **+5.990 ms**
  (9.3365 ms total, ~316× local), +1,005,851 work units, and +8.40 MiB peak
  while adding only **+3,200 retained bytes** for its trace entry (the losing
  proposal's proof reservation is released).
- **Third and fourth turns (`ZxOrdinary` + `ExactMitm` on `(4, 7)`)** add
  **+9.637 ms** (18.973 ms total, ~643× local), +2,012,478 work units, and
  +16.80 MiB peak while adding **+6,400 retained bytes** for two more trace
  entries.
- Comparing `beam_local_native_pair` (**17.156 µs**, 3,285 work, 151,400 peak
  bytes) with `terminal_accepted_pair` (**5.5912 µs**, 1,386 work, 21,776 peak
  bytes) shows the bounded beam wrapper overhead (~11.6 µs, +1,899 work,
  +129.6 KiB conservative reservation) for admission, ranking, and five local
  proposals around the same single-pair Native V2 fusion.

Every dispatched worker request spawns a bounded `prlimit` subprocess with
pipe I/O threads in `quest-optimizer-client` before the parent runs its
independent exact verifier. On this small circuit, subprocess creation and
IPC dominate wall time by roughly two orders of magnitude over local search.
Consequently, the worker path is appropriate for bounded searches where
external rules can achieve meaningful Clifford+T reductions (here 7 → 5
instructions with an `ExactReplayed` certificate), not as an unguarded
per-gate default.

## Environment and reproduction

- Host: 8-vCPU Linux KVM guest (`Linux 7.0.0-48-generic x86_64 GNU/Linux`),
  `Intel Xeon Processor (Cascadelake)`.
- Toolchain: clean [devenv shell](../../devenv.nix) supplying GCC 16.2.0,
  MPICH 5.0.2, serial HDF5, and [QuEST 4.3.0](../../nix/quest.nix)
  (Release, double precision, OpenMP, MPI/SUBCOMM enabled; GPU backends
  disabled). These benchmarks exercise pure Rust compiler crates without
  invoking QuEST, MPI, or HDF5.

```text
rustc 1.102.0-nightly (3839a756d 2026-12-08)
binary: rustc
commit-hash: 3839a756d1176bb00e7013adf66e7319e3a2e0e4
commit-date: 2026-12-08
host: x86_64-unknown-linux-gnu
release: 1.102.0-nightly
LLVM version: 23.1.7
```

Reproduce inside `devenv shell --clean` from the measured checkout (set
`CARGO_TARGET_DIR` to a non-tmpfs directory):

```sh
export FI_PROVIDER=tcp CARGO_BUILD_JOBS=2
export QUEST_OPTIMIZER_WORKER_BIN="$CARGO_TARGET_DIR/release/quest-optimizer-worker"
cargo build --release --locked -p quest-optimizer-worker --all-features
cargo bench --locked -p quest-compile --bench compiler --no-run
cargo bench --locked -p quest-compile --bench compiler --all-features --no-run
/usr/bin/taskset -c 5 cargo bench --locked -p quest-compile --bench compiler --all-features -- "compiler/beam_" --warm-up-time 1 --measurement-time 3 --sample-size 40 --noplot
/usr/bin/taskset -c 5 cargo bench --locked -p quest-compile --bench compiler -- "compiler/terminal_" --warm-up-time 1 --measurement-time 3 --sample-size 40 --noplot
```

## Verification suite

All 22 acceptance checks ran inside `devenv shell --clean` with
`CARGO_BUILD_JOBS=2`, `FI_PROVIDER=tcp`, and `CARGO_TARGET_DIR` on non-tmpfs
storage at `e76667473da145796f51a376096f98f1609460d6`:

| Check | Result |
| --- | --- |
| `cargo build --workspace --locked` | Pass (exit 0) |
| `cargo build --workspace --all-features --locked` | Pass (exit 0) |
| `cargo nextest run --workspace --locked` | Pass (exit 0; summary omitted in non-TTY pipe) |
| `cargo nextest run --workspace --all-features --locked` | Pass (exit 0; summary omitted in non-TTY pipe) |
| `cargo test --doc --workspace --locked` | Pass (64 passed, 0 failed, 1 ignored) |
| `cargo test --doc --workspace --all-features --locked` | Pass (70 passed, 0 failed, 1 ignored) |
| `cargo nextest run -p quest-qsp --all-features --release --run-ignored only --locked` | Pass (exit 0) |
| `cargo nextest run --locked -p quest-compile --no-default-features --no-tests=fail` | Pass (exit 0) |
| `cargo nextest run --locked -p quest-compile --no-default-features --features workers --no-tests=fail` | Pass (exit 0) |
| `cargo nextest run --locked -p quest-compile --no-default-features --features macros --no-tests=fail` | Pass (exit 0) |
| `cargo nextest run --locked -p quest-compile --no-default-features --features synthesis --no-tests=fail` | Pass (exit 0) |
| `cargo nextest run --locked -p quest-rs --no-default-features --no-tests=fail` | Pass (exit 0) |
| `cargo nextest run --locked -p quest-rs --features mpi --test collective_step_mpi --test collective_owners --no-tests=fail` | Pass (exit 0) |
| `cargo nextest run --locked -p quest-cfd --no-default-features --no-tests=fail` | Pass (exit 0) |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | Pass (exit 0) |
| `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings` | Pass (exit 0) |
| `cargo fmt --all -- --check` | Pass (exit 0) |
| `cargo run --locked -p xtask -- generate-quest-bindings --check` | Pass (exit 0) |
| `cargo run --locked -p xtask -- check-native-consumers` | Pass (exit 0; temp work dir removed) |
| `cargo doc --workspace --all-features --no-deps --locked` | Pass (exit 0) |
| `mdbook build docs/book` | Pass (exit 0) |
| `cargo run --locked -p quest-rs --example minimal` | Pass (exit 0; Bell state `[0.7071067811865475, 0, 0, 0.7071067811865475]`) |

## Limitations

- Single-run measurements in a virtual machine; intervals exclude
  between-run, between-host, and non-Linux variation.
- Worker measurements are Linux-only (`quest-optimizer-client` uses `prlimit`).
- Byte counts come from the compiler admission ledger, not process RSS.
- Criterion timings exclude input construction, `optimizer::Client` setup,
  independent verification checks, outcome drop, native preparation, and
  simulation kernels.
- No multi-rank, GPU, or end-to-end solver speedup is claimed.
