# Migrating to distributed jobs

[ADR 0042](adr/0042-scope-each-distributed-job-to-one-rank-group.md)
records the destination. This inventory uses
[the code at `1982002`](https://github.com/eessmann/quest-rs/tree/1982002e25f2cae3a40827705128849d6dd6398f).
At that revision `collective/environment/program.rs` still converts
programs to flat regions and evaluates classical output separately.
[Compact local admission](../crates/runtime/quest/src/execution/structured/coherent.rs)
derives the partition from width and rank count. The job must check it
against the actual register. The new distributed path still needs
[public acceptance](testing-plan.md#test-distributed-jobs).

Follow the [map-wide rule](adr/0033-passes-work-on-sections-and-region-types-retire-last.md#temporary-breaks).
Before retiring a workflow, record its last working revision or fixture,
commands, inputs, expected full complex amplitudes, outputs, seeds,
logical queries, failures, peak memory and timings. Include the CLI,
persisted cases and the CFD layout at one, two and four ranks. Identify
any missing runs. Keep independent references and useful local workflows.

## Checkpoints

| Issue | What changes and what to verify |
|---|---|
| [#277](https://github.com/eessmann/quest-rs/issues/277) | Record the decision, terms, callers and tests before changing the collective caller. |
| [#278](https://github.com/eessmann/quest-rs/issues/278) → [#281](https://github.com/eessmann/quest-rs/issues/281) | Stream checked identity and frozen output. Join them to [#211](https://github.com/eessmann/quest-rs/issues/211) admission and native requests. Preserve [#247](https://github.com/eessmann/quest-rs/issues/247) storage independently. |
| [#279](https://github.com/eessmann/quest-rs/issues/279) → [#280](https://github.com/eessmann/quest-rs/issues/280) | Establish scoped groups, root reporting and teardown, then register ownership, deployment, early release and recovery. |
| [#212](https://github.com/eessmann/quest-rs/issues/212) → [#213](https://github.com/eessmann/quest-rs/issues/213) | Connect the job to one preparation agreement, then run the admitted program. Demonstrate rejection and reuse before the public switch. |
| [#257](https://github.com/eessmann/quest-rs/issues/257) | Move `Program<Executable>`, `TargetProgram`, `TargetRegion` and `FusedRegion` into job preparation, including the library option. Preserve target selection, claims, leases, physical order and step charges. Remove the recorder, transcript, conversion methods, per-gate storage and redundant evaluation with their last callers. |
| [#258](https://github.com/eessmann/quest-rs/issues/258) and [#244](https://github.com/eessmann/quest-rs/issues/244) | Move native QSVT, CLI, CFD, examples and consumers with the coordinated public changes in #251–#259 and #243. Check retained source identity even at degree zero. Account for every gap below in both issues and the pull request. Remove obsolete interfaces at the switch. |
| [#218](https://github.com/eessmann/quest-rs/issues/218)–[#221](https://github.com/eessmann/quest-rs/issues/221) and [#139](https://github.com/eessmann/quest-rs/issues/139) | Compare independent results, measure resource use, audit deletion and update usage guides. Run [Linux acceptance](../CONTRIBUTING.md#checks) and report actual ranks, failures, unavailable checks and slowdowns. |

## Replace the callers

Paths below are relative to `crates/runtime/quest` unless qualified.
The public `MpiCommunicator::threaded` and `CollectiveEnvironment::messages`
use a separate application context. Internal lanes use the transport
context. Both reach `MpiThreadView`. In `src/collective/mpi/lane.rs`,
the byte, typed and chunked paired calls reach rsmpi's
`send_receive_into_with_tags`. Retire that chain and the separate blocking
send and receive loops. **Do not introduce `MPI_Sendrecv` or equivalent
paired blocking loops**, including in test helpers.

| Existing caller or traffic | Replacement or removal |
|---|---|
| `src/collective`, MPI module doctests, `tests/collective_owners.rs`, `collective_step.rs`, `collective_step_mpi.rs`, `collective_initialization_budget.rs`, `collective_runtime.rs` | Remove the application communicator, public owners, manual steps, lanes, thread views and message status. Preserve rejection, recovery, capacity, isolation and abort checks through jobs. Replace threaded message tests with handle confinement checks. Replace exchange witnesses with supervised failures during and after a bounded exchange. |
| `examples/support/mpi.rs` ring gather, barrier, all, maximum and root broadcast | Move fixture coordination, timing and root input to bounded stages. Update `mpi_prepared_reuse`, `matching_load_probe`, `qsvt_matching_timing`, `sparse_capacity`, `persisted_weighted_transform` and the tests importing the helper. Preserve independent expectations outside the operation under test. |
| `examples/mpi_large_count.rs` and `lane.rs` chunk tests | Exercise bounded collective chunks on world and split groups. Preserve uneven and empty inputs, rejected lengths, tails and the [real count boundary](verification/2026-10-06-large-count-mpi.md). |
| `examples/persisted_weighted_transform/execution.rs` partner packets | Scan all 64 local values per chunk for the norm. Only entries 0 and 32 contribute to the paired residual. Batch just those exported values. Preserve the six partials, chunk grouping and rank fold. Update payload receipts and verify forward and adjoint residuals. |
| `src/distributed_constraints/wire.rs` and `tests/distributed_constraints.rs` | Broadcast the owner's scalar. Preserve the binary reduction tree for addition and `hypot`, lower rank on the left at each stride. Keep a separate reference calculation. |
| `src/qsvt/amplitude_preparation/tree.rs` | Route bounded classical masses, phases and Walsh coefficients. Preserve tree order and signs. Generate gates for coherent preparation. |
| `src/qsvt/matching/preprocess/transport.rs`, `src/qsvt/persisted_matching/reverse.rs`, publish and load | Route bounded counts, requests, replies and reverse records. Keep colours, completion, coverage, cycle leaders, frozen angles, buckets and manifest checks. |
| `src/qsvt/matching/{batched,collective}/transport.rs` | Keep classical validation of completion records. Delete scalar and batched amplitude routing, including count and payload exchanges, staging and indexed updates. Use the common gate stream and QuEST execution in #146. |
| `src/qsvt/source_transform/layout.rs` projector phases | Retire the local amplitude read, phase update and write loop. Use the portable projector rotation. |
| `quest-qsvt-cli/src/distributed.rs` and `distributed/wire.rs` | Create workers, read HDF5 and synthesise once on the group root. Admit length and capacity before chunked broadcast, decode on every rank and agree on the plan. Exercise `embedded` and `overlap` in `distributed_application`. |
| `quest-cfd/src/physical_space` constraint, pressure, `force_collective` and `time_collective` stages | Use assigned rows, bounded halo requests and replies and ordered reductions. Retain the independent dense comparisons, including the `force_collective` test's reference sum. |
| `quest-cfd/src/histories` box KvN, distributed history, probability and temporal observation | Keep row assignment, the collective zero-RHS exit and ordered observable folds. Replace test messages in `box_kvn_history.rs` and `distributed_history/factory_tests.rs` with independent fixtures. Replace the temporal test's readiness packet and blocked receive with supervised post-projection failure witnesses. |

The test users of `support/mpi.rs` are `amplitude_preparation_collective`,
`matching_collective`, `matching_persisted`, `matching_persisted_preparation`,
`matching_preprocess`, `persisted_weighted_transform`,
`source_transform_collective` and the CFD tests `distributed_history`
and `force_collective`. Port the remaining collective suites, including
unitary, replay, overlap, two-branch, weighted matching, routing
telemetry and solver readout. Include the CFD `distributed_history` example.
Update the [installed MPI consumer](verification/fixtures/native-mpi-consumer/src/main.rs)
to allocate before preparation. Retain its one-, two-, four- and eight-rank
deployment, Bell, projection and shutdown checks. Keep historical
measurement fixtures tied to their recorded revisions.

## Restore any deferred workflows

At #257 and #258, port callers that can use the job directly. If a
workflow still relies on custom amplitude execution, removing it now
avoids porting an executor due for deletion. Preserve classical
preprocessing, stored routines, the pure QSVT model and independent
solver checks. Record any loss of distributed matching, persisted or
weighted transforms, coherent right-hand-side preparation, dependent
CLI commands, examples or CFD solves. Keep the core distributed program
usable independently.

- [#265](https://github.com/eessmann/quest-rs/issues/265) provides initial
  loading and admitted gate patches on the actual deployment.
  [#266](https://github.com/eessmann/quest-rs/issues/266) separates
  unnormalised projection from the coherent projector rotation.
- Review the supported QuEST local readout operation separately. Isolate
  the `read_local_qureg_amps` bridge over `cpuAmps` for existing users.
  Remove it once the backend operation passes the local readout checks.
  No new raw access. Small independent comparisons can use matching
  public global reads.
- [#146](https://github.com/eessmann/quest-rs/issues/146) restores
  deferred distributed workflows with sharded inputs, portable gates,
  explicit projections and supported readout. Recheck CLI commands,
  persisted solves, CFD observables and actual query and gate counts.
  Repeat public checks after [#142](https://github.com/eessmann/quest-rs/issues/142)
  if the builder changes later. Audit every gap at the close of
  [#108](https://github.com/eessmann/quest-rs/issues/108).
