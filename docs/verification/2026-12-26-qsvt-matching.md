# Warm QSVT matching transforms in the CFD standard layout, 2026-12-26

Sharing queries across the two response states halved the observed query count.
The shared schedule ran faster in 17 of 18 pairs. **Two-rank pair 6 was 7.61%
slower**, taking 652.40 ms against 606.26 ms. All pairs contribute to the results.

| Execution | Degree | Queries before → after | Baseline ms | Shared ms | Paired speedup |
| --- | ---: | ---: | ---: | ---: | ---: |
| CPU | 51 | 102 → 51 | 344.64 (342.43–351.54) | 320.81 (318.25–323.09) | 1.079× (1.067–1.090) |
| MPI, 2 ranks | 25 | 50 → 25 | 756.43 (606.26–762.96) | 644.76 (526.99–655.95) | 1.173× (0.929–1.448) |
| MPI, 4 ranks | 25 | 50 → 25 | 1084.06 (1032.81–1162.83) | 970.52 (845.05–985.35) | 1.136× (1.049–1.320) |

Each launch produced the median of three timed applies after one warm-up.
The table gives medians and ranges over six launches per revision.
Speedup is the median of the six within-pair ratios, baseline time divided
by shared time. Each cell below gives baseline / shared milliseconds and
the ratio from unrounded nanoseconds. The [raw CSV](data/2026-12-26-qsvt-matching.csv)
retains all 108 samples, launch order, query counts and medians.

| Pair | First launch | CPU | MPI, 2 ranks | MPI, 4 ranks |
| ---: | --- | ---: | ---: | ---: |
| 1 | Baseline | 347.64 / 319.03 (1.090×) | 754.10 / 639.67 (1.179×) | 1115.23 / 845.05 (1.320×) |
| 2 | Shared | 351.54 / 323.09 (1.088×) | 744.48 / 655.95 (1.135×) | 1052.89 / 961.32 (1.095×) |
| 3 | Baseline | 342.43 / 320.97 (1.067×) | 758.76 / 649.85 (1.168×) | 1033.68 / 985.35 (1.049×) |
| 4 | Shared | 344.15 / 320.64 (1.073×) | 762.96 / 526.99 (1.448×) | 1125.72 / 957.12 (1.176×) |
| 5 | Baseline | 344.05 / 322.31 (1.067×) | 759.32 / 550.07 (1.380×) | 1162.83 / 983.34 (1.183×) |
| 6 | Shared | 345.12 / 318.25 (1.084×) | 606.26 / 652.40 (0.929×) | 1032.81 / 979.72 (1.054×) |

## Scope and method

The [timing example](../../crates/runtime/quest/examples/qsvt_matching_timing.rs)
uses a complex five-point stencil on a 32 × 32 grid with open boundaries.
The 15-qubit register has the response on qubit 14. Each launch prepares one
matching transform and initializes the register to zero before every apply.
Timing covers a complete forward apply with admission and no outer controls.
Each MPI sample uses the slowest rank. Preparation, initialization, the
pre-apply barrier, gathering times and checking total probability are outside
the timer. Every run passed the probability check within 1e−10 of one and
reported the expected query count.

These timings cover warm execution of one transform on one host. They do
not establish an end-to-end solver speedup or a scaling curve. The phases
are deterministic test inputs and the CPU and MPI degrees differ. Six
pairs capture some run-to-run variation, including a 1672.05 ms baseline
sample in four-rank pair 5. The ranges are observed extrema.

## Reproduction

The run lasted from 09:55:48 to 09:57:46 UTC on a Linux x86-64 KVM guest
with eight logical Intel Xeon (Cascadelake) CPUs. Other workspace builds
were paused. The [clean devenv shell](../../devenv.nix) supplied MPICH
5.0.2 and [QuEST 4.3.0](../../nix/quest.nix) with binary64, OpenMP, MPI
and subcommunicators enabled, GPU support and deprecated APIs disabled.
The shell also supplied serial HDF5. Neither executable linked it.
Both releases used rustc 1.102.0-nightly
(`3839a756d1176bb00e7013adf66e7319e3a2e0e4`, 2026-12-08),
host `x86_64-unknown-linux-gnu`, LLVM 23.1.7.

| Revision | Saved executable | SHA-256 |
| --- | --- | --- |
| `d54e476` (baseline) | `qsvt_matching_timing_153` | `271a4e290b32ea296edbf5dbaead63178df385a15743868617e858718cb9fa93` |
| `68972cf` (shared) | `qsvt_matching_timing_154` | `b690d4a6941d0935b2abff8b6b565e262c430b0026425ded897f2e146f0b2ee9` |

Run this command in each checkout, using `id=153` for the baseline and
`id=154` for the shared schedule.

```sh
devenv shell --clean -- bash -c '
  set -e
  export HOME="$1" CARGO_TARGET_DIR="$PWD/target/issue-$2" CARGO_PROFILE_DEV_DEBUG=0 FI_PROVIDER=tcp
  cargo build --release --locked -p quest-rs --features qsvt,mpi --example qsvt_matching_timing
  cp "$CARGO_TARGET_DIR/release/examples/qsvt_matching_timing" "target/qsvt_matching_timing_$2"
' bash "$HOME" "$id"
```

Copy the saved baseline into the shared checkout's `target` directory.
Run the following there. The executable launches its own MPI ranks.

```sh
devenv shell --clean -- bash -c '
  set -e
  export HOME="$1" CARGO_TARGET_DIR="$PWD/target/issue-154" CARGO_PROFILE_DEV_DEBUG=0
  export FI_PROVIDER=tcp OMP_NUM_THREADS=1
  for ranks in 1 2 4; do
    for pair in 1 2 3 4 5 6; do
      if (( pair % 2 )); then order="153 154"; else order="154 153"; fi
      for id in $order; do
        echo "pair=$pair id=$id"
        "target/qsvt_matching_timing_$id" "$ranks"
      done
    done
  done
' bash "$HOME"
```
