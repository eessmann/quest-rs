# A failed run leaves the register indeterminate

A failed run used to promise that exactly the operations before the failure had been applied, and errors counted them. Keeping that promise fixes every gate in place relative to any arithmetic that can fail. We withdraw it, so that gates can move: after a failed run the register's state is unspecified. No workspace caller relied on the old promise, and a failed run already returned no outputs or measurement results.

## Decision

- **Register.** A run that fails after run admission leaves an **indeterminate register**. A run rejected at admission leaves the register untouched.
- **Order.** Measurements and resets stay in program order relative to every **classical failure**. Gates, matrices, channels and barriers do not. A failed run therefore draws the same random numbers however it was optimised, and later runs in the same process are unaffected.
- **Error.** It reports the cause, the location, the call context and how many measurements and resets completed. It carries no gate count, outputs or measurement results.
- **Enforcement.** `quest` refuses to run on or read an indeterminate register until it is reinitialised. One explicit call accepts the unspecified state for debugging.
- **Which failure.** The first classical failure in program order is the one reported. A pass may not remove one, or add one to a path that had none. Resource limits and native failures may appear at a different point after optimisation.

There is no mode that keeps the old promise.

## Considered Options

- **Keep the exact prefix.** We did this. The count described the compiled program, so fusion already changed it, and it stopped gates crossing any integer operation that could overflow.
- **Promise nothing at all, including measurements.** Simpler to state, but optimisation would change how many random numbers a failed run draws, and with them every later sample in the process.
- **Return completed measurement results with the error.** A long loop makes them unbounded.
- **Document the rule without enforcing it.** Reusing the register would give plausible wrong numbers with no error.

## Consequences

- MPI is unchanged. Classical work runs during preparation, so a classical failure is a **rejection** before the **commit point**, and a native failure after it is a **job abort** ([ADR 0003](0003-divergence-and-panics-abort-the-job.md)).
- QSVT composites follow the same register rule. Their completed stage count stays, because stages are never reordered.
- An ordering that exists only for failures or sampling is not a physical dependency, so it never counts towards depth.
- The code, the book, the crate READMEs and the tests that assert the prefix change together when this ships. Until then the old contract holds.

Decided in [What is guaranteed about a register when a run fails?](https://github.com/eessmann/quest-rs/issues/109).
