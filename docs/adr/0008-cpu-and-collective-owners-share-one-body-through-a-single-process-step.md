# CPU and collective owners share one body through a single-process step

The collective step has two adapters. The
[distributed job](0042-scope-each-distributed-job-to-one-rank-group.md)
owns the private MPI adapter. Even a one-rank MPI job runs bootstrap,
mandatory admission and teardown. A plain `Environment` runs the step
as the identity.
- an agreement returns the rank's own verdict;
- `agree_max` returns its input;
- `ranks()` is 1;
- `commit` runs the native effect.

So an owner that exists in both a CPU and a collective form is written once, generic over the execution context, instead of as two copies whose admission and walk drift apart. This is sound because a plain `Environment` can never be distributed: its builder rejects every distribution mode. Owners whose kernels genuinely differ, such as the CPU and MPI matching, stay two adapters of their own seam.

## Considered Options

- **Two thin shells over a shared pure core**, the way `dryrun` already serves the weighted-matching transform. Each shell still repeats its admission sequence, its ownership and node checks, and its walk, so the twins keep drifting apart. The two matching transforms lacked outer controls, admission, limits and telemetry, which the weighted one had.
- **The MPI adapter only**, as first decided in [Collective step: responsibilities, adapters and abort contract](https://github.com/eessmann/quest-rs/issues/5). CPU code would stay outside the step and keep its own copy of every operation.

## Consequences

- Opening a step during another step's admission aborts on both adapters.
  A job retains ownership even when a caller drops a handle.
- A failure inside the native effect differs by adapter. Under MPI it is a job abort. On a single process it is a returned `Err`, and the register is unspecified, because there are no peers to diverge.
- CPU tests cover shared logic. Real MPI jobs exercise admission,
  execution and teardown together on the actual deployment.
- The first owners to collapse are the QSVT transform executor and the weighted matching sum. The QSVT composites and the replay gate executor follow. Every other CPU/collective pair stays two adapters (ADR-0017).

Decided in [Prepared source: one native transform executor](https://github.com/eessmann/quest-rs/issues/12).
