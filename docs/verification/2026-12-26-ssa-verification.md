# SSA verification before linear qubits, 2026-12-26

This is the baseline for [#171](https://github.com/eessmann/quest-rs/issues/171)
and the cost comparison in [#138](https://github.com/eessmann/quest-rs/issues/138).
The [example](../../crates/compiler/quest-language/examples/verify_ssa.rs)
ran against the unmodified verifier at
`aabfa1c26849c080a181065346a383553e4c4696`, the merge of
[#170](https://github.com/eessmann/quest-rs/pull/170).

## What was measured

Each process imports the deterministic OpenQASM sources once with default
limits and converts each admitted program back to an SSA candidate. Each
call clones that candidate before starting the clock. The timer covers
one public `ssa::Program::verify` call, including publication of the verified
snapshot. Checking the result and dropping the snapshot happen after the
clock stops. Any error fails the run. No simulator runs.

Each case gets 10 warm-up batches and 101 recorded batches per process.
For `feedback`, `calls` and `early_exit`, each batch averages 100 separately
timed calls. All other batches measure one call. An initial pilot with one
call per batch showed more than twofold variation in the launch medians
for the two smallest cases. All results below use the revised method. The
[per-launch results](data/2026-12-26-ssa-verification.csv) give the 26th,
51st and 76th sorted times in nanoseconds. The table gives the median of
the three launch medians and their range. Sizes count UTF-8 source bytes,
SSA instructions and block arguments across all regions.

| Case | Bytes | Regions | Blocks | Instructions | Arguments | Median (µs) | Range (µs) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `feedback` | 163 | 1 | 4 | 13 | 7 | 10.487 | 10.482–10.591 |
| `calls` | 308 | 3 | 3 | 12 | 3 | 11.224 | 10.931–11.557 |
| `early_exit` | 127 | 1 | 8 | 23 | 19 | 27.995 | 27.897–29.080 |
| `straight` | 63285 | 1 | 1 | 12433 | 1 | 7113.869 | 7060.311–7117.268 |
| `adjacent_loops` | 3513 | 1 | 241 | 1202 | 7621 | 5225.914 | 5169.422–5230.776 |
| `indexed_loops` | 4173 | 1 | 421 | 1142 | 13471 | 11690.801 | 11419.029–11698.748 |
| `register` | 10118 | 1 | 601 | 1202 | 601 | 2148.742 | 2100.171–2153.295 |
| `separate` | 9599 | 1 | 601 | 665 | 601 | 19322.912 | 19069.828–20054.967 |

- `feedback` broadcasts H, measures one qubit and branches to reset or CX.
  `calls` passes an alias selected at run time through nested calls.
  `early_exit` breaks out of an indexed loop and ends with a barrier.
- `straight` uses a fresh xorshift64 sequence seeded with 171 to place
  5,000 H and CX gates on 64 qubits. It matches the scale and gate families
  of the [prototype](https://github.com/eessmann/quest-rs/issues/115#issuecomment-8077516550).
  The positions differ, so the prototype's depth and timings do not apply.
- Each large loop case has 60 loops on a 64-qubit register. One uses
  adjacent indices and a fixed position. The other branches on an input
  before using that input and the loop counter as indices.
- `register` and `separate` contain the same 200 conditionals, each choosing
  X or CX. One declares a single 64-qubit register and the other declares
  64 qubits separately. Separate declarations also need fewer index constants,
  so this pair cannot isolate the cost of block arguments alone.

## Reproduction

```sh
cargo run --release --locked -p quest-language --example verify_ssa
```

The recorded runs used the default crate features, the workspace release
profile with thin LTO and the [clean devenv shell](../../devenv.nix).
Run from the repository root, choosing an available CPU for affinity.

```sh
devenv shell --clean -- bash -c '
  set -e
  export HOME="$1" CARGO_TARGET_DIR="$PWD/target/build-171" CARGO_PROFILE_DEV_DEBUG=0 FI_PROVIDER=tcp
  cargo build --locked --release -p quest-language --example verify_ssa
  for i in 1 2 3; do
    /usr/bin/taskset -c 5 "$CARGO_TARGET_DIR/release/examples/verify_ssa" > "$CARGO_TARGET_DIR/launch-$i.csv"
  done
' bash "$HOME"
```

The release binary had SHA-256
`7649058927b7a7608847e4ab2ad507f8658ed0508ac9cb807f6a9326e39b46e7`.
The Linux x86-64 KVM guest reported eight logical Intel Xeon (Cascadelake)
CPUs. Rustc was 1.102.0-nightly
(`3839a756d1176bb00e7013adf66e7319e3a2e0e4`, 2026-12-08),
host `x86_64-unknown-linux-gnu`, LLVM 23.1.7. The shell supplied
[QuEST 4.3.0](../../nix/quest.nix), MPICH 5.0.2 and serial HDF5 1.14.6.
QuEST enabled binary64, OpenMP, MPI and subcommunicators and disabled GPU
support and deprecated APIs. The example links none of those libraries.

The three launches ran from 17:16:08 to 17:16:27 UTC on logical CPU 5
with other workspace builds paused. Affinity cannot exclude activity on
the physical host.
Small cases include clock overhead. The figures describe this machine and
these inputs. To assess a change, rerun both revisions on the same quiet
host, alternate their order and compare each case with itself. Keep the
sources, limits, feature set and timer boundaries fixed.
