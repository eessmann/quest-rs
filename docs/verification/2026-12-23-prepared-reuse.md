# Prepared resource reuse, 2026-12-23

Measured [bounded gate and matrix reuse](../book/src/prepared-reuse.md)
at `5ef7a40` on x86-64 Linux under KVM. The guest reported an Intel Xeon
Processor (Cascadelake) with eight logical CPUs. A clean devenv shell
provided Rust 1.102.0-nightly (`3839a756d`), QuEST 4.3.0 and MPICH 5.0.2.

## Checks and reproduction

```sh
export FI_PROVIDER=tcp OMP_NUM_THREADS=1
cargo test --release --locked -p quest-rs --features mpi --test tutorials
cargo run --release --locked -p quest-rs --features mpi --example prepared_reuse
taskset -c 5 cargo bench --locked -p quest-rs --features mpi --bench runtime -- runtime/reuse_ --warm-up-time 1 --measurement-time 3 --sample-size 40 --noplot
taskset -c 6,7 cargo run --release --locked -p quest-rs --features mpi --example mpi_prepared_reuse
```

The [tutorial test](../../crates/quest/tests/tutorials.rs) uses 32 generated
pairs of angles. It drops the library, runs the two owners in reverse order,
checks both complex amplitudes within 10⁻¹³ of exp(±iθ/2)/√2, checks the
separate matrix pairs and verifies release of both owners' ledger charges.

Both tutorial tests and the example passed in release mode with MPI
enabled. The 26 local benchmark checks passed with Criterion's `--test`.
Formatting, strict Clippy for the tutorial test, examples and runtime
benchmark, and the mdBook build passed. Nightly reported its existing
trait solver fallback for `generic_const_exprs` in `quest-polynomial`.

The integration run at `63f916f1` covered `quest-compile`, `quest-language`,
`quest-optimizer-worker` and `quest-rs`. Nextest passed 709 of 710 selected
tests across 99 binaries. The eight-rank memory case in
`matching_preprocess` exceeded its 90-second deadline with five CPUs
available. Rerunning the same binary with all eight CPUs and
`--test-threads=1 --nocapture` passed both tests in 13.07 seconds.
The previously timed-out eight-rank step took 5.673 seconds.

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
every preparation timer. Each replay uses an already exercised owner and includes normal
run admission. Compilation, input resets, verification, result inspection
and owner teardown are outside both timers. Cold and warm refer to library
contents at preparation. All replay measurements start warm.

## Retained storage

Both ranks reported the same counts and sizes. The MPI column gives one
rank's owner charge. It includes the structured plan, coherent region
and common output. Each process pays for its own library. These are
managed charges, excluding the register, temporary admission work and
untracked process memory.

| Plan and setup | Static gates | Private | Shared | Variants | Pairs | CPU owner B | MPI owner B | Library B |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Repeated, private | 64 | 1 | 0 | 0 | 0 | 184620 | 208716 | 0 |
| Repeated, cold | 64 | 0 | 1 | 0 | 0 | 184540 | 208636 | 120 |
| Repeated, warm | 64 | 0 | 1 | 0 | 0 | 184540 | 208636 | 120 |
| Distinct, private | 64 | 64 | 0 | 0 | 0 | 189660 | 213756 | 0 |
| Distinct, cold | 64 | 0 | 64 | 0 | 0 | 184540 | 208636 | 7680 |
| Distinct, warm | 64 | 0 | 64 | 0 | 0 | 184540 | 208636 | 7680 |
| Binding, private | 64 | 2 | 0 | 0 | 0 | 184764 | 208860 | 0 |
| Binding, changed | 64 | 0 | 2 | 0 | 0 | 184604 | 208700 | 400 |
| Binding, full | 64 | 1 | 1 | 0 | 0 | 184684 | 208780 | 120 |
| Matrix, cloned | 0 | 0 | 0 | 2 | 1 | 15726 | 16350 | 0 |
| Matrix, separate | 0 | 0 | 0 | 2 | 2 | 17238 | 17862 | 0 |
| Nested, private | 2 | 4 | 0 | 0 | 0 | 18886 | 19356 | 0 |
| Nested, warm | 2 | 0 | 4 | 0 | 0 | 18566 | 19036 | 480 |

For the distinct actions the library costs 7,680 bytes while the owner
charge falls by 5,120 bytes. The [guide's worked example](../book/src/prepared-reuse.md#total-the-storage)
shows why one owner costs 2,560 bytes more overall and two simultaneous
owners save 2,560 bytes. The changed binding retains three library entries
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
| Repeated, private | 11.433 [11.292–11.616] | 348.70 [345.71–352.69] |
| Repeated, cold | 11.064 [11.011–11.126] | 350.50 [347.44–354.50] |
| Repeated, warm | 11.016 [10.924–11.136] | 357.09 [354.66–360.66] |
| Distinct, private | 23.016 [22.926–23.107] | 351.89 [349.43–354.40] |
| Distinct, cold | 21.466 [21.372–21.571] | 342.07 [340.70–343.49] |
| Distinct, warm | 20.448 [20.356–20.551] | 347.45 [345.72–348.89] |
| Binding, private | 11.640 [11.582–11.703] | 347.48 [345.67–349.18] |
| Binding, changed | 11.585 [11.508–11.675] | 348.53 [346.71–350.53] |
| Binding, full | 11.695 [11.611–11.780] | 341.93 [340.50–343.47] |
| Matrix, cloned | 9.4284 [9.3828–9.4721] | 10.600 [10.535–10.675] |
| Matrix, separate | 18.665 [18.577–18.755] | 10.510 [10.456–10.568] |
| Nested, private | 3.2534 [3.2389–3.2682] | 30.951 [30.699–31.231] |
| Nested, warm | 2.9791 [2.9628–2.9918] | 31.149 [30.962–31.368] |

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
| Repeated, private | 285.04 [258.904–375.164] | 924.218 [865.508–1014.451] |
| Repeated, cold | 283.821 [261.779–352.931] | 945.319 [911.201–1012.03] |
| Repeated, warm | 275.417 [258.731–332.281] | 941.49 [866.497–1005.19] |
| Distinct, private | 309.756 [290.29–366.941] | 923.35 [873.042–1014.099] |
| Distinct, cold | 301.56 [285.61–367.628] | 912.644 [867.832–1061.524] |
| Distinct, warm | 308.381 [283.434–352.012] | 913.477 [868.504–986.661] |
| Binding, private | 283.513 [266.369–319.708] | 900.698 [867.641–987.583] |
| Binding, changed | 293.482 [266.095–322.459] | 925.924 [865.031–1084.726] |
| Binding, full | 292.905 [267.594–325.687] | 924.511 [864.801–983.809] |
| Matrix, cloned | 70.082 [68.59–102.16] | 29.033 [28.74–40.889] |
| Matrix, separate | 119.873 [110.558–151.562] | 29.133 [28.827–68.561] |
| Nested, private | 43.255 [42.64–69.744] | 65.504 [61.905–90.017] |
| Nested, warm | 43.261 [40.051–110.113] | 67.055 [64.96–90.86] |

## Interpreting the measurements

Using one matrix pair for two profiles reduced the owner's charge by
1,512 bytes on both deployments. CPU preparation measured 9.43 µs for
cloned storage and 18.67 µs for separate storage. Both still execute two
matrix applications. Their MPI median replay times differed by 0.1 µs.

For 64 distinct rotations the CPU preparation estimate was 20.45 µs
with a populated library and 23.02 µs privately. The three binding cases
had overlapping CPU preparation intervals. Their MPI medians also put
private preparation ahead of both library cases in this run. The data
give no general speed advantage to carrying a library across bindings.
Replay performs no library lookup. Its ordering across the variants
varied by case.

These small, fixed-order experiments include timer and scheduling noise.
They compare preparation choices within each deployment. The CPU path
runs the structured interpreter and the MPI path runs a coherent region,
so dividing their times would confound execution path with rank count.
The data cover only these small CPU circuits on a single host.
Optimizer forecasts supply none of these timings.
