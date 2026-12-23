# Prepared resource reuse, 2026-12-23

The first [prepared resource reuse](../book/src/prepared-reuse.md) run used
`5ef7a40`. The storage and timing tables below come from a new run at
`19e5048`, after adding live library accounting and separating temporary
matrix storage from the owner charge.

The x86-64 Linux guest under KVM reported an Intel Xeon Processor
(Cascadelake) with eight logical CPUs. The [clean devenv shell](../../devenv.nix)
provided serial HDF5, MPICH 5.0.2 and the [QuEST 4.3.0 build](../../nix/quest.nix)
with binary64 precision, MPI, subcommunicators and OpenMP enabled.
The deprecated API and GPU backends were disabled. The preflight and the
timed rerun reported the same `rustc -Vv` output.

```text
rustc 1.102.0-nightly (3839a756d 2026-12-08)
binary: rustc
commit-hash: 3839a756d1176bb00e7013adf66e7319e3a2e0e4
commit-date: 2026-12-08
host: x86_64-unknown-linux-gnu
release: 1.102.0-nightly
LLVM version: 23.1.7
```

## Checks and reproduction

```sh
export FI_PROVIDER=tcp OMP_NUM_THREADS=1 CARGO_BUILD_JOBS=4
rustc -Vv
cargo test --release --locked -p quest-rs --features mpi --test tutorials
cargo run --release --locked -p quest-rs --features mpi --example prepared_reuse
taskset -c 6,7 cargo run --release --locked -p quest-rs --features mpi --example mpi_prepared_reuse
taskset -c 5 cargo bench --locked -p quest-rs --features mpi --bench runtime -- runtime/reuse_ --warm-up-time 1 --measurement-time 3 --sample-size 40 --noplot
```

The [tutorial test](../../crates/quest/tests/tutorials.rs) uses 32 generated
pairs of angles. It drops the library, runs the two owners in reverse order,
checks both complex amplitudes within 10⁻¹³ of exp(±iθ/2)/√2, checks the
separate matrix pairs and verifies release of both owners' ledger charges.

At `5ef7a40`, both tutorial tests and the example passed in release
mode with MPI enabled. The 26 local benchmark checks passed with
Criterion's `--test`. Formatting, strict Clippy for the tutorial test,
examples and runtime benchmark, and the mdBook build passed. Nightly
reported its existing trait solver fallback for `generic_const_exprs` in `quest-polynomial`.

The integration run at `63f916f1` covered `quest-compile`, `quest-language`,
`quest-optimizer-worker` and `quest-rs`. Nextest passed 709 of 710 selected
tests across 99 binaries. The eight-rank memory case in
`matching_preprocess` exceeded its 90-second deadline with five CPUs
available. Rerunning the same binary with all eight CPUs and
`--test-threads=1 --nocapture` passed both tests in 13.07 seconds.
The previously timed-out eight-rank step took 5.673 seconds.

The focused checks for the rerun at `19e5048` used the same native environment.

```sh
cargo nextest run --all-features --locked -p quest-language -p quest-compile -p quest-rs \
  --test vm_contract --test optimizer_contract --test gate_recipe_library --lib --test structured_runtime \
  -E 'test(preparation::ledger) | test(unitary_controls_tests) | test(overlapping_owners) | test(bound_owners)' --no-fail-fast
cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
```

Nextest passed all 25 selected ledger, collective admission and owner
tests. Two simultaneous owners shared one action and used a distinct
second action each. Dropping the library freed an unused entry. Both
owner drop orders released the remaining actions on their final use.
Separate ledger snapshots
shared a decomposition while enforcing independent memory and
validation limits. Native tests used a single environment per process.

A two-profile ledger test independently sized the retained CPU pair,
dispatch slots and control states at 744 bytes plus the compact source.
A separate admission test kept the first owner's uploads reserved
until materialization. A second owner exceeded the remaining budget
while those transfers were live and fit immediately after their release.
The all-feature workspace Clippy run passed with all targets and
`-D warnings`.

## What each row measures

Both drivers use [the same three-qubit plans](../../crates/quest/examples/support/reuse.rs)
and the plus state. Before timing a case, they compare every complex
amplitude to an analytic value, rejecting non-finite errors and absolute
errors above 10⁻¹². They check each report against the expected counts
and the owner's change in charged bytes, then require restoration to the
register-only baseline after teardown.

- **Repeated** applies Ry(1/32) to qubit 2 sixty-four times. **Distinct**
  uses Ry(i/1024) for i from 1 through 64. The reference applies one
  y rotation with total angle 2 or 2.03125. Private preparation uses the
  ordinary API. Cold starts with an empty library. Warm seeds that library
  from the same plan in untimed setup and drops the seeding owner.
- **Binding** alternates 32 constant Ry(1/32) and 32 bound Ry(θ) on
  qubit 2. All three rows time θ = −1/16, giving a total angle of −1.
  Changed and full seed θ = 1/16 before each preparation. Changed inserts
  the new action on its first use. Full retains just the constant, so
  all 32 uses of the new angle share one private allocation. The normal
  library caps are 10,000 growth work units, 64 entries and 16,384 bytes.
  The full case lowers the entry limit to one.
- **Matrix** applies the dense unitary [[0, i], [1, 0]] to qubit 2 when
  qubit 0 is zero and to qubit 1 when it is one. Only rows with the
  selected target bit zero pick up a factor of i. The two descriptors
  use either cloned storage or independently admitted equal matrices.
- **Nested** calls a retained wrapper forward and adjoint on opposite
  signs of qubit 0. Its leaf runs only when qubit 1 is one. Rz(3/8)
  on qubit 2 and a scalar phase of 1/8 give phases −1/16, 1/16,
  5/16 and −5/16 at indices 2, 3, 6 and 7. The two static gates
  contribute four distinct actions across the two directions.

Each preparation starts with a cloned executable and includes admission,
any library insertions, private fallback and native allocation. For library
cases the caller creates a fresh library and recreates any seed outside
every preparation timer. Each replay uses an already exercised owner
and includes normal run admission. Compilation, input resets, verification,
result inspection and owner teardown are outside both timers. Cold and
warm refer to library contents at preparation. All replay measurements
start warm.

## Retained storage

Both ranks reported the same counts and sizes. The MPI column gives one
rank's owner charge. It includes the structured plan, coherent region
and common output. Each process pays for its own library. These are
managed charges, excluding the register, temporary admission work and
untracked process memory.

The library charge includes the index, each distinct decomposition and
one 24-byte counter on this build. An empty library costs zero. Dropping
the library releases the index and unused entries. Each shared
decomposition stays charged through its last user. A read-only observer
keeps only the counter alive.

For each matrix pair the budget uses a conservative native allowance of
10 times the entry bytes on CPU or 14 times on GPU, including overhead. Two
additional copies cover the forward and adjoint transfers during upload.
Temporary lookup trees, pair requests, vector growth and uploads count
during admission. The owner keeps the compact source, native allowance,
pair slot and signed dispatch records. These modeled charges differ
from Native V2's payload count and do not measure resident memory.

| Plan and setup | Static gates | Private | Shared | Variants | Pairs | CPU owner B | MPI owner B | Library B |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Repeated, private | 64 | 1 | 0 | 0 | 0 | 184628 | 208724 | 0 |
| Repeated, cold | 64 | 0 | 1 | 0 | 0 | 184540 | 208636 | 152 |
| Repeated, warm | 64 | 0 | 1 | 0 | 0 | 184540 | 208636 | 152 |
| Distinct, private | 64 | 64 | 0 | 0 | 0 | 190172 | 214268 | 0 |
| Distinct, cold | 64 | 0 | 64 | 0 | 0 | 184540 | 208636 | 8216 |
| Distinct, warm | 64 | 0 | 64 | 0 | 0 | 184540 | 208636 | 8216 |
| Binding, private | 64 | 2 | 0 | 0 | 0 | 184780 | 208876 | 0 |
| Binding, changed | 64 | 0 | 2 | 0 | 0 | 184604 | 208700 | 448 |
| Binding, full | 64 | 1 | 1 | 0 | 0 | 184692 | 208788 | 152 |
| Matrix, cloned | 0 | 0 | 0 | 2 | 1 | 12486 | 13110 | 0 |
| Matrix, separate | 0 | 0 | 0 | 2 | 2 | 13414 | 14038 | 0 |
| Nested, private | 2 | 4 | 0 | 0 | 0 | 18918 | 19388 | 0 |
| Nested, warm | 2 | 0 | 4 | 0 | 0 | 18566 | 19036 | 536 |

For the distinct actions the library costs 8,216 bytes while the owner
charge falls by 5,632 bytes. The [guide's worked example](../book/src/prepared-reuse.md#total-the-storage)
shows why one owner costs 2,584 bytes more overall and two simultaneous
owners save 3,048 bytes. The changed binding retains three library entries
including the old angle. Only two belong to the measured owner.

## Single-core Criterion

The [CPU driver](../../crates/quest/benches/runtime/reuse.rs) ran on
logical CPU 5 with native threading and GPU disabled. Criterion 0.8.2
used 40 samples, one second of warmup and a three-second measurement
target per operation. Each cell gives the point estimate and its 95%
confidence interval in microseconds. Preparation uses a batch size of
one. Each replay timer wraps only `run`.

| Plan and setup | Prepare µs [95% CI] | Replay µs [95% CI] |
| --- | ---: | ---: |
| Repeated, private | 12.338 [11.174–14.192] | 349.38 [345.20–355.12] |
| Repeated, cold | 11.343 [11.291–11.398] | 359.76 [352.69–370.02] |
| Repeated, warm | 11.244 [11.191–11.291] | 361.09 [356.68–366.18] |
| Distinct, private | 23.713 [23.629–23.795] | 353.34 [352.03–354.66] |
| Distinct, cold | 23.028 [22.891–23.166] | 348.53 [346.75–350.19] |
| Distinct, warm | 21.009 [20.896–21.121] | 356.79 [353.37–361.27] |
| Binding, private | 11.746 [11.668–11.817] | 345.06 [343.14–347.52] |
| Binding, changed | 11.657 [11.570–11.755] | 358.70 [349.14–374.17] |
| Binding, full | 11.731 [11.646–11.828] | 354.99 [353.08–357.37] |
| Matrix, cloned | 10.067 [9.9707–10.206] | 10.415 [10.353–10.484] |
| Matrix, separate | 17.934 [17.830–18.070] | 10.375 [10.239–10.564] |
| Nested, private | 3.1722 [3.1562–3.1930] | 31.439 [31.132–31.872] |
| Nested, warm | 3.0292 [3.0141–3.0495] | 31.422 [31.180–31.666] |

## Local two-rank MPI

The [MPI example](../../crates/quest/examples/mpi_prepared_reuse.rs)
launches two ranks under a 60-second supervisor. The command uses CPUs
6 and 7 together. The driver checks that both ranks share a host and
that each owns four amplitudes. Qubit 2 spans the partition boundary.
Preparation includes coherent conversion and collective agreements.

Every rank runs the same 10 warmups and 101 measured iterations for
each operation. An application barrier precedes each timer. After the
timer stops, the ranks exchange elapsed nanoseconds. Each cell gives
the median and observed minimum and maximum of the per-iteration rank
maxima in microseconds. These ranges include scheduling delays. They
describe one run and have no confidence level.

| Plan and setup | Prepare µs [range] | Replay µs [range] |
| --- | ---: | ---: |
| Repeated, private | 272.641 [260.71–299.454] | 911.764 [864.151–1055.003] |
| Repeated, cold | 272.563 [258.731–301.331] | 876.711 [864.019–940.028] |
| Repeated, warm | 273.068 [260.22–301.048] | 876.531 [863.131–1020.524] |
| Distinct, private | 306.579 [293.307–350.161] | 879.26 [862.003–998.672] |
| Distinct, cold | 301.203 [289.626–324.472] | 905.179 [873.49–977.029] |
| Distinct, warm | 298.076 [284.856–338.756] | 874.905 [863.835–997.661] |
| Binding, private | 283.258 [268.505–324.722] | 882.149 [863.772–1109.635] |
| Binding, changed | 279.705 [268.443–305.044] | 873.633 [862.571–932.202] |
| Binding, full | 282.412 [269.864–316.08] | 871.641 [861.997–976.574] |
| Matrix, cloned | 70.458 [68.414–100.477] | 29.253 [29.003–53.394] |
| Matrix, separate | 113.286 [110.499–138.534] | 29.018 [28.791–40.696] |
| Nested, private | 41.052 [40.594–64.404] | 62.208 [61.889–121.481] |
| Nested, warm | 40.368 [39.927–64.094] | 62.008 [61.553–107.752] |

## Interpreting the measurements

Using cloned storage and one matrix pair for two profiles reduced the
owner's charge by 928 bytes on both deployments. CPU preparation took
10.067 µs for cloned storage and 17.934 µs for separate storage. Both
still execute two matrix applications. The MPI median replay times
differed by 0.235 µs.

For 64 distinct rotations, the CPU preparation estimate was 21.009 µs
with a populated library and 23.713 µs privately. The three binding
cases had overlapping CPU preparation intervals. Their MPI preparation
medians ranged from 279.705 µs for a changed binding to 283.258 µs for
a private owner. All three MPI ranges overlapped. These measurements
give no general speed advantage to carrying a library across bindings.
Replay performs no library lookup.

These small, fixed-order experiments include timer and scheduling noise.
They compare preparation choices within each deployment. The CPU path
runs the structured interpreter and the MPI path runs a coherent region,
so dividing their times would confound execution path with rank count.
The data cover only these small CPU circuits on a single host.
Optimizer forecasts supply none of these timings.
