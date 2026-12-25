# Schedule bounded beam search and organize crate domains

Four beam pass implementations repeated candidate binding, proof ownership,
and lease transfer while using fractional per-family worker quotas that
could starve later families or obscure why a worker request ran. Meanwhile,
the five circuit and solver crates mixed flat files, forwarding modules, and
wildcard re-exports at their roots, hiding domain invariants and forcing
downstream consumers to depend on implementation layout.

## Decision

### Private beam search owner and typed proposals

Keep one private search owner responsible for the original binding authority,
candidate pool, shared budget ledger, report, incumbent selection, and final
publication. Each generator family returns a typed candidate proposal
carrying its own lease and proof kind:

- Local ideal rewrites (`Exact`, `Gaussian`, `Pmh`, `Parity`) return exact
  ideal proposals.
- Bound parity returns a bound proposal with no ideal-source rewrite.
- Optional worker families return distinct typed proposals: ZX proposals with
  exact region certificates, exact meet-in-the-middle proposals with exact
  certificates, rotation synthesis proposals with rotation certificates and
  tracked error allowances, and approximate meet-in-the-middle proposals with
  approximate region certificates and tracked error allowances.

Separate exact, rotation, and approximate proof histories remain distinct on
each candidate and in the final report. Do not introduce a generic worker
trait or a public generator registry: windows, seeds, error allowances, and
[independent parent verifiers](0002-independent-verifiers-are-deliberate-duplication.md)
differ across families, and keeping the scheduler explicit preserves
auditability.

One private module owns the whole **worker turn**: finding a window, reserving
resources, dispatching the request, settling the reply and recording the trace.
The families plug into it through a closed enum, and each keeps its own find
step, window type and proof type. Settling takes the worker's reply as a value,
so its rules are tested without starting a process.

### Local-first expansion and rotating worker sweeps

At each ranked parent in a round, run local exact, linear, and parity
generators once, then perform one **worker sweep**. Each sweep gives every
eligible family at most one turn in fixed order:

1. ZX simplification (ordinary and expanded ZX share one turn per sweep,
   trying ordinary windows first).
2. Exact meet-in-the-middle.
3. Rotation synthesis (at most once per parent).
4. Approximate meet-in-the-middle.

Each turn strictly advances its window cursor or retires its mode. After the
initial sweep across the ranked frontier, repeat worker sweeps in stable
parent order until no mode makes progress, the candidate cap is reached, or
the shared **worker request cap** is reached.

Replace fractional per-family quotas with one shared hard cap across all
families, modes, and parents. A turn finds its window before it checks the
worker cap, reserves proof storage or reads a seed. An **empty turn**, caused by
a missing window or an ordering exclusion, costs only its local probe work,
charged to the shared ledger. It consumes no candidate, worker slot or seed.
Only actual dispatch consumes a slot and advances the deterministic seed.
`WorkerLimit` is reported only when the cap turns away a window that was found.
Local generators remain available after the worker cap stops further dispatch.

### Bounded trace, evidence separation, precedence, and failures

Reserve ledger storage and exact vector capacity for the bounded **request
trace** and failure summary buffers before any dispatch occurs. A worker-free
search never allocates either buffer. Each trace entry records round, stable
parent ordinal, family and mode, seed, optional window, and typed
disposition (`AdmittedImproved`, `AdmittedNotImproved`,
`RejectedAdmission`, `MitmOutcome`, `Declined`, `Timeout`, or
`WorkerFailed`).

Keep the request trace strictly distinct from winner evidence on the
published path: losing checked proposals remain visible in the trace with
their disposition, while `BeamReport` retains certificates only for the
selected ancestor lineage. Preserve strict comparable incumbent updates
(ties keep the incumbent), exact scalar phases, and exact cumulative error
allowances under the [scoped claim contract](0022-scope-optimizer-claims-and-admit-live-resources.md).

Stop-reason precedence preserves higher-severity limits without overwriting
them with lower-severity ones:

1. `Timeout` / `WorkerFailed` (highest)
2. `WorkLimit` / `StorageLimit`
3. `WorkerLimit`
4. `GeneratorLimit` / `Unscorable`
5. `CandidateLimit` / `RoundLimit`
6. `Complete` / `Exhausted` (lowest; `NoSearchConfigured` was removed in ADR 0026)

Fallback and failure rules:

- Local budget exhaustion or worker admission rejection (`WorkerError::Budget`)
  records the exhaustion (and `RejectedAdmission` if dispatched) and lets
  other generators continue.
- A reply that exceeds a size limit, or that the parent cannot afford to verify,
  is an admission rejection in every family. It records `RejectedAdmission` and
  lets other generators continue, because its proof was never found to be wrong.
- Explicit worker candidate declines (`WorkerError::Worker(Candidate)`)
  consume their slot and seed, record `Declined` with bounded diagnostic text,
  and let other generators continue.
- Worker timeouts (`WorkerError::Worker(Timeout)`) record `Timeout`, set
  `StopReason::Timeout`, and stop the search while preserving the last
  admitted publication.
- A worker process that dies after it started records `WorkerFailed` with its
  bounded exit status and diagnostic text, sets `StopReason::WorkerFailed`, and
  stops the search in the same way as a timeout.
- Ordering failures before dispatch retire that mode. Ordering failures after
  dispatch, proofs that were checked and failed, malformed worker responses,
  workers that cannot be started, and arithmetic errors are hard failures
  returned to the caller.

### Domain organization across the five crates

Organize every top-level source family in `quest-language`, `quest-compile`,
`quest`, `quest-qsvt`, and `quest-cfd` into domain directories with small
module roots enforcing each crate's invariants, without introducing
[compatibility shims](0001-no-compatibility-shims.md):

- **`quest-language`**: domain directories `angle`, `classical`, `diagnostic`,
  `gates`, `matrix`, `payload`, `quantum` (with `model`, `program`, and
  `storage` subdirectories), `rational`, `semantic`, `source`, `ssa` (with
  `verify`), `syntax`, and `vm`. Common entry types remain at the root; glob
  re-exports of `gates`, `source`, `diagnostic`, and `render` are removed.
- **`quest-compile`**: domain directories `beam`, `builder`, `classical`,
  `diagnostics`, `dispatch_recipe`, `generator`, `optimize`,
  `optimizer_contracts`, `oracle`, `structured`, and `workers`. Redundant
  `matrix` and `error` forwarding modules and the `workers::*` wildcard
  re-export are removed. Preserved optimizer and standalone pass APIs remain
  at the root and in `prelude`.
- **`quest` (`quest-rs`)**: domain directories `collective`,
  `distributed_constraints`, `environment`, `error`, `execution`,
  `native_admission`, `output_storage`, `preparation`, and `qsvt`. Replace
  `pub use quest_compile::*;` with a curated everyday surface; specialist
  compiler modules (`language`, `qasm`, `classical`, `dispatch_recipe`,
  AST/SSA, artifacts) stay in `quest-compile`. Expose `quest::preparation`
  for `PreparationReport`, `GateRecipeLibrary`, `GateRecipeStorage`, and
  `RecipeLimits`.
- **`quest-qsvt`**: domain directories `analysis`, `canonical`, `encoding`,
  `matching`, `matching_directory`, `materialize`, `portfolio`, `reciprocal`,
  `replay`, `state_preparation`, `structured`, and `transform`. Only
  `Complex64`, `MatrixPolicy`, `OracleFragment`, `Error`, `Result`, and
  `NumericalPolicy` remain at the root; `owned_replay`, `pauli`, `matrix`, and
  `replay_transform` are retired. Error conversions from language angle and
  matrix errors are preserved.
- **`quest-cfd`**: domain directories `cases`, `configuration_space`,
  `geometry`, `histories`, `lift`, `lifting`, `physical_space`, `polynomial`,
  `readout`, `resources`, and `solve`. Only `CfdError` remains at the root;
  legacy flat modules and glob re-exports (`bdm`, `box_geometry`, `burgers`,
  `cavity_observations`, `constructed_resources`, `cylinder`,
  `cylinder_high_order`, `kdv`, `observations`, `physical_model`,
  `reference_rk4`, `simplex`, `storage`) are removed or moved into their
  domain directories.

Both `quest-compile` and `quest` expose a hidden `__macro_support` module so
`circuit!` and `circuit_file!` expand cleanly even when either dependency is
renamed in a downstream `Cargo.toml`.

## Alternatives and consequences

- A generic worker trait or public generator registry would add abstraction
  machinery over heterogeneous window rules, seed ownership, and independent
  proof types without simplifying verification or admission.
- Keeping fractional per-family quotas would preserve unpredictable
  starvation across families. A single shared hard cap makes scheduling
  deterministic and directly auditable via the request trace.
- Retaining forwarding modules or the `quest` wildcard would slow migration
  and allow parallel import paths to drift. Breaking changes migrated all
  workspace consumers together; external callers follow the
  [domain import migration guide](../domain-import-migration.md).
- Worker-enabled search pays real subprocess creation and IPC overhead per
  dispatched request on Linux; local-only search avoids that overhead and
  allocates zero trace buffers. See the
  [2026-12-24 verification record](../verification/2026-12-24-beam-search-and-domains.md)
  for measured CPU timings, storage, and trade-offs.

This decision changes scheduling, proof ownership, and crate organization. It
introduces no public generator registry, new backend, approximation rule,
scoring objective, or artifact format.

Amended on 2026-12-25 to give the worker turn one owner, define what an empty
turn costs, and settle over-long replies and worker crashes the same way in every
family. Before that, an over-long rotation or meet-in-the-middle reply and any
worker crash discarded the best result already found.

Decided in [Organize the five circuit and solver crates and schedule bounded beam search](https://github.com/eessmann/quest-rs/issues/87)
and its [decision comment](https://github.com/eessmann/quest-rs/issues/71#issuecomment-8028156409).
