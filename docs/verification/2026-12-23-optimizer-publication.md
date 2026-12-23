# Optimizer claims and bounded fusion, 2026-12-23

Measured [CPU terminal searches](../../crates/quest-compile/benches/compiler/terminal.rs)
at `b1d418909c50f781abb94eaf2622fcad96dda9c7`.
The five cases use the public `BoundRegion::schedule_and_fuse` with
[Native V2](../book/src/optimization.md#native-v2) default weights.
The deployment models a local CPU state vector, rank zero of one,
with GPU, distributed execution and multithreading disabled. It has
two amplitudes for one wire and four for two wires.

## Workload checks

Before timing each case, the benchmark checked the input payload, both
completion statuses, selected claim, order, fusion count, output length
and charged product work. It also checked that dropping the result
released every allowance. The [independent scalar evaluator](../../crates/quest-compile/tests/differential/reference.rs)
compared every complex amplitude from every basis input. It evaluates
gate actions directly and uses scalar arithmetic for supplied matrices.
The absolute tolerance was 10⁻¹². These are regression checks for these
circuits. They confer no general error bound.

- The first two cases applied 31 copies of S as numerical matrices,
  either sharing one allocation or using 31 equal allocations.
  Both produced one matrix after 30 products.
- The next two cases applied H and then X. One expected execution
  justified preparing the product. At 1/100,000 expected executions
  preparation cost outweighed the per-run reduction. Both attempts
  paid for multiplication. The rejected case retained the original
  snapshot and reported `Unchanged`. All other cases reported
  `NumericalRounding`.
- The long case repeated S on wire 0, X on 0, X on 1 and S on 1
  fifteen times. A one-wire product limit allowed 30 pairs in the
  original order. Regrouping by wire allowed 58 more products and won
  with two output instructions. Both orders contributed to work.

All cases used one expected execution except the rejected pair. Terminal
limits were 64 instructions per window, four wires per product (one
in the long case), 32 factors, 1 MiB of simultaneous new matrix storage
per order and 64 MiB of provenance. Each request started with a fresh
ledger for 10,000,000 work units and 256 MiB.

## Measurements

Criterion's slope estimates and 95% confidence intervals are in microseconds
per complete terminal search. The maximum error is the largest absolute
complex entry error measured before timing. Outliers use Criterion's
classification. The table uses its reported estimates directly.

| Input | Estimate (µs) | Interval (µs) | Max error | Outliers in 40 samples |
| --- | ---: | ---: | ---: | --- |
| Shared S × 31 | 80.040 | 79.778–80.386 | 0 | 1 low severe, 1 low mild, 1 high severe |
| Separate S × 31 | 84.035 | 83.525–84.554 | 0 | 2 high mild |
| H then X, accepted | 5.7521 | 5.7141–5.7902 | 1.11 × 10⁻¹⁶ | 1 high mild, 1 high severe |
| H then X, rejected | 5.2612 | 5.2300–5.2939 | 0 | 2 high mild |
| Competing orders, 60 gates | 435.13 | 433.82–436.49 | 9.80 × 10⁻¹⁶ | 3 high mild |

Criterion also compared this run with its saved baseline from `637abef`.
It flagged a regression for shared S (+2.46% in time, 95% interval
+1.79% to +3.21%). It classified the changes for the 60-gate search
(+1.63%) and the rejected pair (−0.91%) as within its noise threshold.
It detected no change for separate S or the accepted pair. These
percentages come from Criterion's comparison of samples. The two
revisions ran at different times without a controlled comparison,
so the data cannot attribute the changes to a particular edit.

Each attempted product charged 16 × 2³ = 128 matrix work units.
The request totals include matrix work. Matrix bytes cover distinct
padded inputs, the highest single-order peak including temporaries, and
the surviving payload. Request bytes cover the complete ledger across
orders. Retained bytes were sampled with the outcome still live.

| Input | Matrix work | Total work | Matrix bytes in / peak / out | Request peak bytes | Retained bytes |
| --- | ---: | ---: | ---: | ---: | ---: |
| Shared S × 31 | 3,840 | 28,534 | 128 / 384 / 128 | 154,640 | 9,872 |
| Separate S × 31 | 3,840 | 29,558 | 3,968 / 4,224 / 128 | 202,160 | 9,872 |
| H then X, accepted | 128 | 1,386 | 0 / 384 / 128 | 21,776 | 2,184 |
| H then X, rejected | 128 | 1,373 | 0 / 384 / 0 | 21,776 | 1,688 |
| Competing orders, 60 gates | 11,264 | 243,308 | 0 / 4,096 / 256 | 320,200 | 18,272 |

The equal output sizes of the S chains hide a 47,520-byte difference
in request peaks. The ledger includes conservative allowances for
allocation identities and metadata alongside the payloads. These byte
counts describe admission and provide no measurement of process RSS.

## Environment and reproduction

An eight-vCPU Linux KVM guest reported Intel Xeon Processor (Cascadelake),
x86-64. The clean [devenv shell](../../devenv.nix) supplied GCC 16.2.0,
MPICH 5.0.2, serial HDF5 and [QuEST 4.3.0](../../nix/quest.nix)
in Release mode with double precision, OpenMP and MPI enabled. CUDA,
HIP and cuQuantum were disabled. This benchmark runs the Rust compiler
without invoking QuEST, MPI or HDF5. The build used Cargo 1.102.0-nightly
(`17f7fa48a`), the locked default features of `quest-compile` and the
optimized bench profile with thin LTO. Output of `rustc -Vv` follows.

```text
rustc 1.102.0-nightly (3839a756d 2026-12-08)
binary: rustc
commit-hash: 3839a756d1176bb00e7013adf66e7319e3a2e0e4
commit-date: 2026-12-08
host: x86_64-unknown-linux-gnu
release: 1.102.0-nightly
LLVM version: 23.1.7
```

Run the following from the measured checkout in `devenv shell --clean`.

```sh
export FI_PROVIDER=tcp CARGO_BUILD_JOBS=3
cargo bench --locked -p quest-compile --bench compiler --no-run
/usr/bin/taskset -c 5 cargo bench --locked -p quest-compile --bench compiler -- compiler/terminal_ --warm-up-time 1 --measurement-time 3 --sample-size 40 --noplot
```

Criterion 0.8.2 used 40 samples per case, a one-second warm-up and a
three-second measurement target on logical CPU 5. Each timed iteration
creates the ledger, admits the bound region, searches, verifies, scores
and returns the selected publication. Criterion clones the bound input
during per-iteration setup and drops the result outside timing.
Construction, binding, target setup, correctness checks, native
preparation and simulation are excluded. The intervals describe one
run in a virtual machine. They exclude between-run and between-host
variation. They establish no solver, GPU or distributed speedup.
