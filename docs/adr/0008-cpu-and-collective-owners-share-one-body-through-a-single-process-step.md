# CPU and collective owners share one body through a single-process step

The collective step has two adapters. `CollectiveEnvironment` runs it over MPI. A plain `Environment` runs it as the identity:
- an agreement returns the rank's own verdict;
- `agree_max` returns its input;
- `ranks()` is 1;
- `commit` runs the native effect.

So an owner that exists in both a CPU and a collective form is written once, generic over the execution context, instead of as two copies whose admission and walk drift apart. This is sound because a plain `Environment` can never be distributed: its builder rejects every distribution mode. Owners whose kernels genuinely differ, such as the CPU and MPI matching, stay two adapters of their own seam.

## Considered Options

- **Two thin shells over a shared pure core**, the way `dryrun` already serves the weighted-matching transform. Each shell still repeats its admission sequence, its ownership and node checks, and its walk, so the twins keep drifting apart. The two matching transforms lacked outer controls, admission, limits and telemetry, which the weighted one had.
- **The MPI adapter only**, as first decided in [Collective step: responsibilities, adapters and abort contract](https://github.com/eessmann/quest-rs/issues/5). CPU code would stay outside the step and keep its own copy of every operation.

## Consequences

- Protocol misuse aborts on both adapters, so CPU tests catch protocol bugs without MPI. Misuse means opening a step during another step's admission, including dropping an owner that admission consumed.
- A failure inside the native effect differs by adapter. Under MPI it is a job abort. On a single process it is a returned `Err`, and the register is unspecified, because there are no peers to diverge.
- Code that is identical on both adapters is tested once, on CPU. MPI tests cover only what the MPI adapter adds.
- The first owners to collapse are the QSVT transform executor and the weighted matching sum. Whether other CPU/MPI twins collapse is decided in [CPU/MPI twins: go/no-go on one body through the single-process step](https://github.com/eessmann/quest-rs/issues/29).

Decided in [Prepared source: one native transform executor](https://github.com/eessmann/quest-rs/issues/12).
