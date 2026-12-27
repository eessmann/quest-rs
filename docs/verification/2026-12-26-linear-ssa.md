# Linear SSA verification and execution, 2026-12-26

For [#190](https://github.com/eessmann/quest-rs/issues/190) we checked
the published program at `784c7ee51c0db641c4ad00ed2e46be36da8b3453`
against the [pre-promotion baseline](2026-12-26-ssa-verification.md).
We found no reproducible increase in verification time in these eight
cases. The two loop cases are close enough to treat as comparable.
This measurement says nothing about the cost of promotion, optimization
or execution.

The measurements and counts below are historical. Later review changes
expanded the [interpreter corpus](../../crates/compiler/quest-language/src/vm/reference/corpus/README.md)
and restored `end` in void procedures during promotion. These paired
timings cover the two recorded revisions only.

## Matched verifier times

Each launch runs the [same eight workloads](../../crates/compiler/quest-language/examples/verify_ssa.rs)
in the same order with default features and limits. The timer includes
`ssa::Program::verify` and publication of the checked snapshot. It excludes
source generation, parsing, promotion, candidate cloning, checking success
and dropping the snapshot. Every call succeeded. Each launch uses 10 warm-up
batches and 101 measured batches per case. A batch averages 100 individually
timed calls for the first three cases and one for the others.

Each pair ran both binaries on CPU 5. The baseline went first in odd pairs.
The time columns give the median of 16 launch medians in microseconds.
The change is the median of the 16 individual percentages
`100 × (linear / baseline − 1)` using each pair's launch medians. The last
column spans all pairs. The [launch records](data/2026-12-26-linear-ssa.csv)
give the 26th, 51st and 76th sorted batch times in nanoseconds.

| Case | Baseline (µs) | Linear (µs) | Paired change | Paired range |
| --- | ---: | ---: | ---: | ---: |
| `feedback` | 10.397 | 7.857 | −23.93% | −26.60% to −19.39% |
| `calls` | 11.110 | 8.233 | −25.86% | −29.83% to −22.54% |
| `early_exit` | 28.149 | 22.025 | −22.02% | −24.19% to −19.77% |
| `straight` | 7013.975 | 2327.440 | −66.80% | −67.64% to −65.93% |
| `adjacent_loops` | 5164.915 | 5104.712 | −1.26% | −5.26% to +1.11% |
| `indexed_loops` | 11250.781 | 11038.849 | −2.02% | −6.39% to +0.92% |
| `register` | 2129.103 | 1789.131 | −15.86% | −21.36% to −13.09% |
| `separate` | 18674.712 | 2321.560 | −87.56% | −88.04% to −87.28% |

The first six pairs included two small increases for `adjacent_loops`.
We repeated the entire experiment for ten more pairs to check sensitivity
to order and host variation. We kept all results. In total, four pairs
were slower for `adjacent_loops` and two for `indexed_loops`. The largest
increases were smaller than the median within-launch interquartile spans
(2.68–3.73% of the launch median across those two cases and binaries).
Grouping by which executable ran first gave −1.18% and −1.28% for adjacent
loops, −2.51% and −1.74% for indexed loops, baseline first in each list.
No other case showed an increase in any pair.

## What changed in the candidates

An untimed build of each revision wrote the generated sources before import.
`cmp` found all eight pairs byte-identical. We also counted the definitions
in each candidate before submitting it to the public verifier.
The first number in each pair is the baseline. The last two columns only
exist in the linear form. Counts include the order token. Instruction results
exclude block arguments. Memory results are a subset of classical results.

| Case | Instructions | Classical arguments | Classical results | Memory results | Linear arguments | Linear results |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `feedback` | 13 → 21 | 7 | 15 → 9 | 7 → 1 | 7 | 25 |
| `calls` | 12 → 14 | 3 | 14 → 9 | 8 → 3 | 5 | 14 |
| `early_exit` | 23 → 25 | 19 | 24 → 21 | 5 → 2 | 15 | 22 |
| `straight` | 12433 → 12435 | 1 | 12433 → 7432 | 5001 → 0 | 1 | 7499 |
| `adjacent_loops` | 1202 → 1442 | 7621 | 1262 → 1141 | 182 → 61 | 481 | 1322 |
| `indexed_loops` | 1142 → 1262 | 13471 | 1202 → 1141 | 122 → 61 | 841 | 1082 |
| `register` | 1202 → 2002 | 601 | 1202 → 801 | 402 → 1 | 1201 | 2002 |
| `separate` | 665 → 665 | 601 | 665 → 201 | 465 → 1 | 39001 | 665 |

The timings compare the work required to verify the same source under each
representation. For 5,000 gates, the classical definition table loses 5,001
memory results. [Linear ownership](../../crates/compiler/quest-language/src/ssa/verify/ownership.rs)
uses a dense table for compact IDs with a sparse fallback for edits.
[Definite assignment](../../crates/compiler/quest-language/src/ssa/verify/assignment.rs)
no longer copies facts about every quantum slot through the control-flow
graph. That distinction matters for 64 separate declarations. The two
loop cases still have thousands of classical arguments. These differences
prevent attributing timing changes to a single check.

For 200 branches on 64 qubits, both forms of declaration add 601 order
arguments. One register adds 600 quantum arguments and 64 declarations
add 38,400. The latter still costs more to verify on the new path even
with fewer instruction results. See the [register guidance](../book/src/ssa.md#linear-qubits).

## Timing reproduction

Use Linux x86-64 with the [clean devenv shell](../../devenv.nix). The KVM
guest exposed eight Intel Xeon (Cascadelake) logical CPUs. The two series
ran at 20:11:15–20:12:14 and 20:12:23–20:14:01 UTC with other workspace
builds paused. Affinity cannot exclude contention on the host.
The smallest cases include timer overhead. Rustc was 1.102.0-nightly
(`3839a756d1176bb00e7013adf66e7319e3a2e0e4`, 2026-12-08), LLVM 23.1.7,
host `x86_64-unknown-linux-gnu`. QuEST 4.3.0 used binary64, OpenMP,
MPI and subcommunicators, with GPU and deprecated APIs disabled. The shell
included MPICH 5.0.2 and serial HDF5 1.14.6. The verifier links none of these.

Retain the default-feature release binary from each checkout (thin LTO).
`11cdd81` adds the [#171](https://github.com/eessmann/quest-rs/issues/171)
example and record to `aabfa1c` without changing its verifier.
We reused the recorded executable with SHA-256
`7649058927b7a7608847e4ab2ad507f8658ed0508ac9cb807f6a9326e39b46e7`.
The linear executable had SHA-256
`2780fbc1af33ae3de7f87d45c42b2fd3f9bb3e793d8da82a4158422c94d23df3`.

Run the following from each checkout, with a separate target directory
under each root.

```sh
devenv shell --clean -- bash -c '
  set -eu
  export HOME="$1" CARGO_TARGET_DIR="$PWD/target/verification" CARGO_PROFILE_DEV_DEBUG=0 FI_PROVIDER=tcp
  cargo build --locked --release -p quest-language --example verify_ssa
' bash "$HOME"
```

Then set `BASELINE` and `LINEAR` to the absolute checkout roots. Choose an
available logical CPU and run from the linear checkout.

```sh
devenv shell --clean -- bash -c '
  set -eu
  export HOME="$1" CARGO_PROFILE_DEV_DEBUG=0 FI_PROVIDER=tcp
  old="$2/target/verification/release/examples/verify_ssa"
  new="$3/target/verification/release/examples/verify_ssa"
  mkdir -p target/matched
  for pair in {1..16}; do
    if ((pair % 2)); then order="old new"; else order="new old"; fi
    for version in $order; do
      /usr/bin/taskset -c 5 "${!version}" > "target/matched/$pair-$version.csv"
    done
  done
' bash "$HOME" "$BASELINE" "$LINEAR"
```

To reproduce the size audit on disposable copies, use the same generators
in `examples/verify_ssa.rs`. Write `source.as_bytes()` to a file per case
before `candidate(name, source)?` and compare corresponding files with
`cmp`. For each program, sum `item.results.len()` over all instructions
and count the subset with `ty == quest_language::ssa::Type::Memory`.
On the linear revision also sum `item.linear_definitions().count()`.
The timing harness already prints the other sizes.

## Published execution

The [test corpus](../../crates/compiler/quest-language/src/vm/reference/corpus/README.md)
at `784c7ee` found 368 runnable standalone sources, 88 rejections, 21
literals from generated families and 41 captured template occurrences in
tests, examples and book sources. The [inventory](../../crates/compiler/quest-language/src/vm/reference/corpus/inventory.txt)
counts occurrences, including duplicates. It checks known source patterns
and book includes. Constructed Rust inputs need explicit fixtures.
[Captured templates](../../crates/compiler/quest-language/src/vm/reference/corpus/numerical.md)
account for 35 executable occurrences, three construction or verification
rejections and three UI cases delegated to the compiler's compile-fail test.

Each row fixes a program and classical inputs. Multiple starts exercise
different initial states or seeds. For each start the test-only interpreter
executes an independent lowering of the original syntax before promotion.
The [runner](../../crates/compiler/quest-language/src/vm/reference/corpus/runner.rs)
compares that result with `Interpreter::run` and `run_prepared` on the public
verified program and on each independently verified alternative order.
The [order checks and aggregation command](../../crates/compiler/quest-language/src/vm/reference/corpus/orders.md)
count distinct changed permutations within each row. Orders stay inside
blocks. The table covers calls to the common runner, including original
rows for negative controls. It excludes deliberate order violations and
standalone backend tests.

| Expected result | Rows | Original starts | Changed orders | Gate order changed | Reordered starts |
| --- | ---: | ---: | ---: | ---: | ---: |
| Success | 510 | 1,875 | 673 | 57 | 2,756 |
| Failure on both paths | 59 | 245 | 111 | 2 | 473 |
| Zero-power alias | 1 | 5 | 2 | 0 | 10 |
| Total | 570 | 2,125 | 786 | 59 | 3,239 |

The 2,125 reference starts led to 5,364 direct runs and 5,364 prepared
runs. Successful runs compared full complex states including absolute phase
(`2e-12` per entry), typed outputs including signed zeros, steps and qubit
counts. The dense 64-qubit H/CX examples used [exact signed columns](../../crates/compiler/quest-language/src/vm/reference/corpus/generated/wide.md).
All comparisons checked ordered measurement and reset events and the final
sampling stream position. Failures compared the first cause, span, block,
call context and completed effects without reading the failed register.
The common test backends check interpreter behavior. Native execution
has separate tests.

The one [approved difference](https://github.com/eessmann/quest-rs/issues/138)
is `pow(0) @ cx q[i], q[j];` with `i = 1` and `j = -1` on two qubits. The
reference succeeds. The linear program reports `Alias` at the gate without
drawing a sample. Bounds still take precedence. Two deliberate reorderings
with updated tokens changed a seeded output and the reset count before
division by zero. Both comparisons detected the changes. With stale tokens,
verification refused both candidates.

## Validation and scope

Run in a clean devenv shell with `HOME` restored, a dedicated
`CARGO_TARGET_DIR`, `CARGO_PROFILE_DEV_DEBUG=0` and `FI_PROVIDER=tcp`,
as for the timing build.

```sh
mkdir -p target
cargo test --locked -p quest-language --all-features --lib vm::reference::corpus \
  -- --show-output > target/corpus-output.log
cargo test --locked -p quest-language --example verify_ssa
cargo nextest run --locked -p quest-language --all-features --status-level fail
cargo nextest run --locked -p quest-compile --all-features --status-level fail \
  --test artifact_contract --test saved_program --test classical_contract \
  --test structured_optimization --test structured_terminal --test publication_leases \
  --test differential --test fusion_limits --test terminal_contract --test portable_target_seam
cargo build --locked -p quest-optimizer-worker --features synthesis
export QUEST_TUTORIAL_WORKER="$CARGO_TARGET_DIR/debug/quest-optimizer-worker"
cargo nextest run --locked -p quest-rs --features workers --status-level fail \
  --test runtime --test structured_runtime --test structured_optimization \
  --test oracle_runtime --test structured_workers
mdbook build docs/book
```

- Both example tests and 270 language tests passed. These include the 23
  corpus tests above, malformed ownership and order, exact limits and
  shortfalls, and refusal of version 6 templates.
- All 117 selected compiler tests passed. They cover stored run-time
  indices and fresh dispatch, refusal of version 6 artifacts, the version
  7 fixture, optimization and resource admission.
- All 46 selected native tests passed, including the worker-backed
  synthesis case. They checked full-phase state vectors and density
  matrices, channel execution on density matrices and rejection on state
  vectors, prepared replay, first failures and seeded samples. Rustc warned
  that `quest-polynomial` uses the older trait solver for
  `generic_const_exprs`.
- The book built successfully.

These are focused CPU checks. They exclude MPI execution, GPU execution,
the separate compile-fail suite, workspace-wide acceptance and CI.
