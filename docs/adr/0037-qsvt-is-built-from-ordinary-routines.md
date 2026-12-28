# QSVT is built from ordinary routines

A QSVT transform is generated today as a stream of steps that no compiler pass or cost model can see. A second, dense-matrix version builds the same sequence again. We replace both with one constructor that builds a **routine** from pieces the compiler already understands: calls to the block encoding, **conjugations** and `rz` gates.

## Decision

- **One constructor.** It takes a block encoding, the projector phases and the readout angle. A block encoding is a routine with its two projectors and its scaling. The result is a routine and a record of the degree, projectors and scaling. `ReplayTransform`, `TransformSchedule` and `ValidatedTransform` go. Dense routes retain their meaning and use the same deployment checks.
- **Structure.** The whole transform is a conjugation by a Hadamard on the response qubit. Each phase becomes a portable **projector rotation** with a gate decomposition that flips the response inside the projector, applies `rz` and undoes the flip. Keep the effectful input and output projections separate from these coherent rotations. Queries are paired, so that U, a rotation and U† form a conjugation. At odd degree one query is left over.
- **Nothing special for control.** Controlling a conjugation needs control only on its middle ([ADR 0030](0030-reusable-circuits-are-routines-of-three-kinds.md)). So controlling a whole transform controls no query at even degree and one at odd degree.
- **Dense matrices get plain calls.** A **numerical routine** cannot be the outside of a conjugation. Controlling such a transform controls every query.
- **Stored in full,** within the program's size limit. Queries are shared between the two response branches from the start, so the optimiser needs no QSVT pass.
- **Certificates** stay on the record, tied to the exact phases they cover. The bound on the **success sector** is reported beside the program's total ([ADR 0034](0034-approximation-evidence-is-separate-from-rewrite-claims.md)). The error there is at most the certified bound plus that total.
- **Gate execution.** Use [ADR 0041](0041-prepare-gate-circuits-for-the-actual-deployment.md) for every query, projector rotation and coherent state preparation. Ranks may coordinate a bounded gate stream for distributed inputs without gathering the matrix. Keep one [collective step](0009-prepared-sources-compose-under-one-collective-step.md) per transform. Preserve the shared logical query schedule and measure the actual gates, memory and timings. Remove the dedicated executor and custom amplitude kernels.
- **Combining encodings.** A weighted sum is a conjugation: preparation outside, one controlled call per term inside. Tensor products and Kronecker sums are stored structure too. State preparation stays a **streamed body**.
- **Pauli sums.** A **Pauli sum** gives a block encoding using controlled Pauli gates. Its scaling is exactly the sum of the absolute weights. The preparation angles are rounded, so its error is unknown until we have a checker for it.
- **Independent checks.** Remove `apply_reference` and `replay_reference` everywhere.
  - Compare the block encoded by a small circuit with the source matrix.
  - Compare matching gates with independently constructed small matrices in every amplitude, under signed controls and in both directions.
  - Compare the QSVT routine with its dense two-branch definition built in the test.
- **One solver backend.** Remove the CFD solver's `scalar-reference` backend with the reference implementations. QuEST becomes the only backend.

## Considered Options

- **Keep QSVT as a streamed body with calls inside.** Streamed bodies hold plain gates and passes do not open them ([ADR 0036](0036-a-streamed-body-is-checked-by-streaming-it-both-ways.md)), so the compiler would still see nothing.
- **Recognise a whole QSVT in the target.** Any rewrite could break the pattern. Preparing its constituent operations keeps each decision local to the gates it needs.
- **Expose only the conjugation for projector rotations.** This would obscure the logical operation in cost reports and complicate checking which projector it uses. Keep the operation and its decomposition.
- **Let conjugations hold matrices that are unitary only to a tolerance.** With a matrix unitary to about 1e-6, controlling a degree 8 transform was wrong by about 1e-5.
- **Keep the reference kernels that do not replay their own gates.** Only the matching and sparse-access encodings have one. Any unitary circuit that encodes the right block is a correct encoding, so comparing the block is enough. For equivalence of the full matching circuit, use a separate test construction including the completion columns.
- **Keep the kernels as a solver backend under another name.** Solving would still work without QuEST. It would also leave a second way to run QSVT that the compiler does not see.

## Consequences

- `scalar-reference` is the CFD solver's default today, and the only backend that works without QuEST. Solving will need the `quantum` feature and a QuEST installation. In the one recorded comparison it took 0.7 s and QuEST took 5.8 s, from single runs made at the same time.
- A stored transform takes about 1.6 kB per degree with today's operation type. The largest CFD polynomial on record, of degree 8,105, takes 13 MB. Degree 1,000,000 would take about 2 GB, and the limit refuses it unless raised.
- This follows cost summaries, Pauli gates, patch preparation and portable projections in the [migration plan](0033-passes-work-on-sections-and-region-types-retire-last.md#order).
- The halved schedule's pull request uses the dense two-branch test and does not rewrite `apply_reference`.

Decided in [How does QSVT become structure the optimiser can rewrite?](https://github.com/eessmann/quest-rs/issues/122).
