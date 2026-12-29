# Divergence and panics abort the job while MPI is live

Once ranks may have diverged, quest-rs aborts the whole MPI world, including
independent groups. Before commitment, local refusal and unequal common
inputs are recoverable rejections. In particular the
[distributed job](0042-scope-each-distributed-job-to-one-rank-group.md)
compares the selected prepared owner and register as run inputs. The
following failures require a job abort.
- a handshake mismatch (different operation, sequence number or resource on different ranks), because the ranks' program order has diverged, and whatever they do next, including collective teardown, can hang;
- any failure after a step's commit point, including the rejection of a step nested inside a native effect;
- a failure inside an exchange, because peers may be blocked mid-exchange. Once an exchange has returned on a rank, no peer waits on that rank, so its later failures in the same phase are rejections like any other;
- one rank tearing down a collective owner while its peers are elsewhere (teardown is itself a step, so its handshake mismatches);
- any panic on any thread while the MPI runtime is live. The runtime installs a panic hook that calls `MPI_Abort` on `MPI_COMM_WORLD`. The hook runs before unwinding starts, so it covers `panic = "abort"` builds too.

Every abort first logs one line with the rank, the step's operation and sequence where available, and the cause. When several threads of one rank abort together, the first one's line stands for all of them.

## Considered Options

- **Turn a panic during admission into a "no" vote** with `catch_unwind`, plus a hook active only during native effects and Boost.MPI-style `panicking()` checks in owner destructors. This keeps the job alive, but needs three mechanisms. It also hides a bug (clippy denies `panic`) and assumes local state is sound after unwinding.
- **Return a uniform `Err` on handshake mismatch**, as before. That only moves the hang to the next collective.
- **ULFM revoke and shrink.** They are not in MPI 5.0 and are off by default in Open MPI, and they can't repair a partly mutated QuEST state.

## Consequences

A library installs a process-wide panic hook. While MPI is live, even a panic that unrelated code would catch aborts the job.

The log line and the abort request reach the MPI launcher on separate channels, and MPICH's launcher can exit on the request without reading the rest of stderr. So when stderr is a pipe, the aborting rank first waits until its reader has emptied the pipe, for at most two seconds. Peers may be blocked on this rank meanwhile. That is safe: the wait makes no MPI call and depends only on the reader, never on a peer, the aborting thread returns to no caller, and the abort then ends the blocked peers. A reader that takes nothing for two seconds can still lose the line, but it cannot hold up the abort. A peer that aborts at the same moment may lose its own line once the first request arrives.

Decided in [Collective step: responsibilities, adapters and abort contract](https://github.com/eessmann/quest-rs/issues/5), drawing on [Prior art for collective agreement and abort protocols](https://github.com/eessmann/quest-rs/issues/6). The exchange rule was narrowed from "a phase that has already communicated" in [Collective step: interface sketch against real call sites](https://github.com/eessmann/quest-rs/issues/11).
