# Optimizer forecasts and prepared execution, 2026-12-23

Measured the working tree based on `09331803` with the [Native V2 and
Clifford+T V2 policies](../book/src/optimization.md#choosing-what-to-count).
The machine reported an Intel Xeon Processor (Cascadelake) on x86-64 Linux.
The clean devenv shell used nightly Rust 1.102.0 (`3839a756d`), QuEST 4.3.0
and MPICH 5.0.2.

## Correctness

The [target tests](../../crates/quest-compile/tests/target_forecast.rs)
compare real plans at the exact break-even point. H followed by X costs
10 units per execution. Their dense product costs 5 per execution and
1/8 once for preparation. For an expected execution count of 1/40,
both totals are 1/4. The incumbent wins the tie. Expectations differing
by ±1/(4 × 10¹⁸) give opposite decisions despite rounding to the same
binary64 number.

[Dependency tests](../../crates/quest-compile/tests/clifford_cost.rs)
exercise independent paths, explicit order, classical and stochastic
edges and generated parallel layers. [Communication tests](../../crates/quest-compile/tests/communication_contract.rs)
cover oracle boundaries and matrix dispatch modes. Search keeps the
incumbent when it cannot compare MPI traffic.

All 687 selected nextest tests passed with all features, including local
MPI tests with `FI_PROVIDER=tcp`. Selection covered `quest-language`,
`quest-compile`, `quest-optimizer-worker` and `quest-rs`. The workspace
doctests passed 70 tests with one explicitly ignored build-script example.
Workspace formatting and strict all-target, all-feature Clippy passed.
The compiler and facade also passed checks without default features.
The book built and the `optimize` example ran with exact evidence,
unchanged rounding and final amplitude 1 at basis index 1.

Nightly reported the existing trait solver fallback for
`generic_const_exprs` in `quest-polynomial`. The minimal facade build
also warned about the unused `quest-numerics` dependency.

## Criterion

All measurements used the optimized bench profile, pinned to logical
CPU 5 with a one-second warmup, three-second target measurement time
and 40 samples. The intervals are Criterion's 95% confidence intervals for
each estimate. These are separate measurements of the current code.

```sh
taskset -c 5 cargo bench --locked -p quest-compile --bench compiler -- compiler/cost_ --warm-up-time 1 --measurement-time 3 --sample-size 40 --noplot
taskset -c 5 cargo bench --locked -p quest-rs --bench runtime -- runtime/cost_ --warm-up-time 1 --measurement-time 3 --sample-size 40 --noplot
```

The [compiler cases](../../crates/quest-compile/benches/compiler.rs)
use 32 repetitions of T and U on one target, with a negative and a positive
control on each U. Logical estimation includes dependency depth. Native
forecasting uses a prebuilt plan. Both forecasts create a fresh ledger.
Exact scoring takes the completed native forecast as input.

| Compiler operation | Estimate | Interval |
| --- | ---: | ---: |
| Logical estimate | 8.1755 µs | 8.1176–8.2289 µs |
| Native V2 forecast | 1.7532 µs | 1.7354–1.7752 µs |
| Clifford+T V2 forecast | 8.8313 µs | 8.7817–8.8766 µs |
| Exact native score | 359.45 ns | 357.18–362.13 ns |

The [runtime cases](../../crates/quest/benches/runtime.rs) use six qubits,
twelve groups of Ry, Rz and Rx, and a rotating wire assignment. One case
alternates control signs and the other applies both controls to every gate.
Both use the default local CPU state vector and one expected execution.
Setup checks the fusion decision and compares all 64 complex amplitudes
from the plus state using an absolute tolerance of 10⁻¹². This is a
regression check for these inputs. It gives no general error bound.

| Prepared run | Estimate | Interval |
| --- | ---: | ---: |
| One control, original | 208.25 µs | 206.76–210.63 µs |
| One control, selected | 41.878 µs | 41.702–42.088 µs |
| Two controls, original | 228.28 µs | 226.78–230.43 µs |
| Two controls, selected | 231.11 µs | 230.58–231.73 µs |

The one-control case selected fusion. The two-control case retained the
original and serves as a control measurement. The two measurements of
that unchanged circuit differed by about 1.2%. Each timed iteration runs
the prepared program with its normal admission checks. It excludes
optimization, compilation, preparation, plus-state reset and amplitude
inspection. These measurements cover neither whole-solver performance
nor GPU or distributed execution. The optimizer reads no timing data.
