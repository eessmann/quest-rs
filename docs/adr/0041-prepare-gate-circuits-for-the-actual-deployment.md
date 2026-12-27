# Prepare gate circuits for the actual deployment

Adding MPI ranks can make room for a state vector while making a gate
impossible to execute directly. QuEST replicates a general dense matrix on
each rank. A dense call on k targets also needs at least 2ᵏ local amplitudes.
For example, a four-qubit state on four ranks has four amplitudes per rank.
A three-target dense call needs eight, even if its matrix fits in memory.

## Decision

Every quantum operation remains part of a portable circuit. The QuEST
executor uses public simulator operations. QuEST owns state updates and
amplitude exchange during gates. Explicit input, readout and independent
tests may access amplitudes. Matching, coherent state preparation and
projector rotations follow the same rule as every other circuit.

### Portable operations

| Operation | Meaning | Execution |
|---|---|---|
| Pauli gate | Apply the tensor product P of I, X, Y and Z. | Use a supported Pauli call or apply its letters on their mapped wires. |
| Pauli rotation | Apply exp(−iθP/2). | Use a supported rotation call or the [Pauli ladder](0032-a-pauli-rotation-is-a-core-operation-beside-the-gate-registry.md). |
| Projection | Keep Πψ, or ΠρΠ for a density matrix, with its original weight. | Use a public projector or an equivalent admitted operation. Draw no sample and do no implicit conditioning. |
| Projector rotation | Rotate the response qubit coherently, with opposite angles inside and outside Π. | Flip the response inside Π, apply `rz`, then undo the flip. Both sectors survive. |

Keep the distinctions visible in construction, verification, logical costs
and saved programs. Applying an identity string does nothing. Rotating
about it contributes a global phase. At θ = π a rotation is −iP. Dropping
the factor −i changes a controlled operation.

Direct projection is effectful, even when the answer is the zero vector.
It has no unitary inverse and cannot occur in a coherent gate stream.
An exact projector rotation is unitary. Apply the
[routine kind rules](0030-reusable-circuits-are-routines-of-three-kinds.md)
to numerical embeddings. An unavailable projector cannot be implemented
by unitary gates alone. Reject unsupported operations before effects.

### Choose the circuit during preparation

After [verification](0039-carry-checked-facts-to-their-consumers.md),
the [target](0019-verify-reachable-requirements-and-prepare-target-recipes.md)
knows the register partition, rank placement, memory budgets and supported
operations. Preserve the verified source and the portable artifact.
For a valid unitary operation, take the first admissible route.

1. Use the public QuEST gate directly when it fits.
2. Reuse a checked decomposition or retained circuit structure. A
   **patch circuit** replaces the operation with standard gates and
   smaller matrix gates that fit. Keep usable factors or decline a
   fusion that would prevent execution.
3. For a general dense unitary already held in memory, try bounded
   synthesis. Check the result independently against the actual input.
   If no route fits, reject preparation with the cause before seeding
   or changing a register.

Invalid matrices, bindings or controls fail their original checks.
Decomposition cannot bypass them. Bound work, generated gates, verification
and peak storage per rank and per node. Account for concurrent owners,
copies, scratch, device memory, communication buffers and each leaf's
local amplitude requirement. Reserve before allocation and release failed
attempts. Reuse the admitted plan with its owner, snapshot, control profiles,
deployment and accuracy policy. Charge executed work on every repeat.

### Preserve the accuracy contract

Default to exact behaviour, including ordered operands, signed controls,
adjoints, inactive sectors and global phase. Preserve outputs, error order
and seeded samples. A unitarity tolerance grants no synthesis allowance.

Only a coherent execution may opt into a numerical change. Require an
explicit whole-program synthesis allowance and an
[independent check](0002-independent-verifiers-are-deliberate-duplication.md)
of the operator-norm distance from the original program, including phase.
Compose the bound across calls, repetitions and norm amplification. Reject
an unknown, unverified or excessive bound. Keep this comparison separate
from [approximation evidence](0034-approximation-evidence-is-separate-from-rewrite-claims.md)
against an intended operator, success-sector bounds and execution rounding.
Never use an approximate plan for a stricter contract. If a patch cannot
preserve promised samples or classical results, refuse it before seeding
or effects.

### Distributed QSVT

Preserve structured inputs split across ranks, including persisted
matchings. Ranks may coordinate to produce a deterministic, bounded
stream of gate descriptions without gathering the matrix or storing
the expanded circuit. Agree on the plan and reserve the resources before
commitment. Keep communication outside local admission. Check replay
against the admitted stream. Preserve [one collective step](0009-prepared-sources-compose-under-one-collective-step.md)
per transform and the [MPI failure rules](0003-divergence-and-panics-abort-the-job.md).
QuEST performs the gates. No routine may bypass the circuit by providing
only an amplitude kernel or a record digest.

## Considered options

- Fixing a gate width during portable compilation misses the actual
  partition and the memory already in use.
- Keeping custom amplitude loops would duplicate state-vector operations
  and communication inside the executor.
- Synthesising every operator from a dense matrix would discard useful
  [sparse structure](https://doi.org/10.48550/arXiv.2203.10236).
  [General synthesis](https://doi.org/10.1103/PhysRevLett.93.130502)
  can require exponentially many gates.

## Consequences

The [map](https://github.com/eessmann/quest-rs/issues/108) keeps its seven
steps. [Routines](https://github.com/eessmann/quest-rs/issues/139) keep
their current migration scope. [Pauli gates and rotations](https://github.com/eessmann/quest-rs/issues/144)
extend the portable gate set. After cost summaries,
[patch preparation](https://github.com/eessmann/quest-rs/issues/265) and
[projection operations](https://github.com/eessmann/quest-rs/issues/266)
can proceed independently. [QSVT](https://github.com/eessmann/quest-rs/issues/146)
uses those operations and removes the custom execution paths. A new
distributed input format for arbitrary dense matrices is outside this map.

Keep the shared logical query count. Report the actual gates, peak
memory, preparation time and warm run time on CPU and MPI. A measured
slowdown caused by the gate-only transition is permitted and must be
reported. Other slowdowns still need maintainer agreement.
