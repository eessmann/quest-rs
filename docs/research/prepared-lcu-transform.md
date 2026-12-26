# Prepared weighted matching QSVT and reciprocal replay

`PreparedSourceTransform` runs one QSVT transform over any **prepared source**, on CPU or MPI: a prepared matching, or a `PreparedMatchingLcu` over several. It binds the source, a separate physical response target, a compact `TransformSchedule` and `TransformLimits`, and reuses the phase order and literal adjoint of the portable `ReplayTransform`. No matching header is fabricated for a composite source. MPI matchings keep genuinely sharded coefficient owners and one native scratch state each. There is no production global matrix, circuit, coefficient list or state copy.

```rust,ignore
let source = environment.prepare_matching_lcu(terms, selectors, MatchingLcuLimits::default())?;
let schedule = TransformSchedule::from_phase_sequence(
    source.descriptor().clone(),
    sequence,
    policy,
)?;
let mut transform =
    PreparedSourceTransform::prepare(source, response, schedule, TransformLimits::default())?;
let Applied { envelope, telemetry } = transform.apply(&mut register, false, Controls::NONE)?;
```

A single matching in the standard layout (source qubits at `0..w`, response at `w`) needs neither targets nor a hand-made shard: `Environment::prepare_matching_transform(&replay_transform, limits)` on CPU, `CollectiveEnvironment::prepare_matching_transform(shard, schedule, limits)` over MPI.

Prepare the matchings with the complete register width, already including response and spectator qubits, and prepare the weighted source with its selector targets. The descriptor-only certified schedule factory borrows `CertifiedProjectorPhases`, copies its exact angles/readout and retains its scalar response attestation. The full certificate and its polynomial provenance remain separate caller-owned resources. Neither factory reruns synthesis or replaces the QSP convention algorithm.

Preparation requires the schedule's descriptor to equal the source's: source operator and whole-unitary construction identities, normalization, complete left/right projectors, numerical error options and layout. It is one collective step. The source, response, targets, limits and the whole schedule are its common inputs, streamed into one digest, so ranks that disagree reject together. A rejected preparation drops the source it consumed after its step has closed.

Clean selector projectors, rectangular padding, color/flag failures and inactive signed controls remain coherent. Compact projector free bits are packed in source logical order, including nonzero fixed values and nonzero range starts, before mapping to physical targets. A response Z rotation is a global phase and a controlled phase; this preserves relative phase under outer controls.

## One step per apply

At degree d the schedule streams 2d+4 steps. Both response states share d source queries, alternating U and U†. The other steps are d+1 projector rotations, two response Hadamards and the readout rotation. Each projector rotation applies exp(iφ(2Π − I) ⊗ Z) in one pass over the local amplitudes. Outer controls apply to every step.

`apply` is one collective step (on a plain `Environment`, the single-process one). Its admission walks the schedule and admits each required source orientation once. The native effect then runs the whole schedule. A source exposes both halves separately, so a transform or a weighted sum composes its parts' halves inside its own step and none of them opens another.

An apply therefore either rejects on every rank, with the register and the ledger unchanged, or completes. Under MPI nothing can return an error once the register has changed: a failure in the effect is a job abort. On a single process a native failure is returned and leaves the register unspecified. `admit` runs the same admission with an empty effect.

## The execution envelope

Admission returns one `ExecutionEnvelope`: rank and aggregate work, native dispatches, control calls, application bytes per rank and in total, and the live peak. A composite adds its parts' flows and takes the maximum of their peaks. A matching computes its own flows from its `MatchingShape`. Each projector phase scans the full local native partition with at most 256 temporary amplitudes and makes at most 2 ceil(L/256) local read/write calls; branch probability does not reduce its charge. Application bytes are directional application data and exclude the step's own agreements, the MPI protocol and native internal traffic. Counts of controlled primitives are not Clifford+T or fault-tolerant gate costs.

`ExecutionLimits` is one ceiling envelope, checked component by component and uncapped by default. Limits are stored at preparation and checked once, on the composed envelope, by the apply the caller invoked: a source's own limits govern only its standalone apply. `TransformLimits` adds `max_degree` (10^6 by default); steps, queries and constructor work follow from the degree, the width and the ranks. Node placement comes from the environment builder.

The ledger holds the input register, every matching with its scratch state, the LCU plan, target vectors, the schedule, both projector vectors and the gate executor's workspace, each measured after allocation, and for one apply its control vectors. Caller-retained certificates, synthesis/reference buffers and unrelated external storage require their own reservations. Managed accounting is not an allocator/RSS/native-temporary bound, physical placement proof or multihost measurement. Use OS limits separately when measuring a campaign.

## Reciprocal orientation and scientific qualifications

For A=sum(w_t A_t), prepare matchings for A_t† with conjugated weights. The odd SVT block then approximates the inverse action of A on an in-range RHS. `apply(adjoint=true)` instead applies the literal full transform adjoint; it does not silently change inverse orientation. Use the implemented LCU normalization alpha from the descriptor, including PREP rounding, rather than forcing the nominal sum to equal it bit-for-bit.

Existing `ReciprocalPolynomial::geometric`, synthesis and certification APIs remain unchanged. Rescale unnormalized successful amplitudes by ||b||/(alpha*c), where c is the polynomial's reciprocal scale. Preserve the failure mass. Spectral bounds concern the admitted nonzero subspace; inverse claims additionally need an in-range RHS or a suitable rank/invertibility premise. Unknown preparation/encoding errors remain `None`. A scalar phase certificate alone cannot establish a physical residual bound: uniform source, execution and RHS error premises must also be supplied. Conditional telescoping of a full-unitary source error contributes at most d times that error, separately from phase/native arithmetic and RHS errors. Measured success is diagnostic and does not certify sampling p_min.

The independent bounded native test uses A=.625I+.125iX and the separately constructed source A†. Its singular value is sqrt(.625²+.125²). For degrees 1, 3 and 5, symmetric Wx endpoint phases π/4 with zero interior phases give U00=iT_d and hence selected imaginary response T_d; an independent scalar Chebyshev recurrence predicts the projected block T_d(sigma/alpha) A†/sigma. All-zero Wx phases would give zero in this imaginary-U00 convention. The reciprocal test compares physical rescaled amplitudes directly with (.625I-.125iX)/(.625²+.125²). These are small empirical numerical fixtures with unknown uniform encoding/native error, not a certified physical inverse campaign.

## Focused reproduction

With a matching native QuEST installation and MPI compiler/launcher on PATH:

```sh
export QUEST_ROOT=/path/to/installed/quest
export MPICC=/path/to/matching/mpicc
export PATH=/path/to/matching/mpi/bin:$PATH
cargo test -p quest-qsvt --all-features --test transform_schedule_factories --test owned_replay --test certified_replay_transform --test reciprocal_review
cargo test -p quest-rs --features qsvt,mpi --test execution_envelope --test source_transform --test source_transform_collective
cargo test -p quest-rs --features qsvt,mpi --test matching_lcu --test matching_lcu_collective
```

The whole-register tests compare up to 512 arbitrary amplitudes in both orientations, without and with an outer control, against bounded test-only portable references. The transform runs at 2 and 4 ranks with a system bit in the rank prefix, over a matching, over three terms with selector padding, and over five input owners with zero filtering and actual nonzero-mass underflow; the weighted sum's standalone apply runs at 1/2/4/8 ranks and on a split communicator. Rejections, each ceiling and the one step per call have their own tests. These local MPI fixtures do not establish multihost scaling. Distributed tensors, composition of persisted loaded matchings, global weight ingestion, physical-history decomposition and coherent measurement remain separate stages.
