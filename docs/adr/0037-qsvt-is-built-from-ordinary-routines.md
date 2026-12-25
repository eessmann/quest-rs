# QSVT is built from ordinary routines

A QSVT transform is generated today as a stream of steps that no compiler pass or cost model can see. A second, dense-matrix version builds the same sequence again. We replace both with one constructor that builds a **routine** from pieces the compiler already understands: calls to the block encoding, **conjugations** and `rz` gates.

## Decision

- **One constructor.** It takes a block encoding, the projector phases and the readout angle. A block encoding is a routine with its two projectors and its scaling. The result is a routine and a record of the degree, projectors and scaling. `ReplayTransform`, `TransformSchedule` and `ValidatedTransform` go. The less common dense routes move over unchanged.
- **Structure.** The whole transform is a conjugation by a Hadamard on the response qubit. Each phase becomes a **projector rotation**: a conjugation that flips the response inside the projector, with an `rz` in the middle. Queries are paired, so that U, a rotation and U† form a conjugation. At odd degree one query is left over.
- **Nothing special for control.** Controlling a conjugation needs control only on its middle ([ADR 0030](0030-reusable-circuits-are-routines-of-three-kinds.md)). So controlling a whole transform controls no query at even degree and one at odd degree.
- **Dense matrices get plain calls.** A **numerical routine** cannot be the outside of a conjugation. Controlling such a transform controls every query.
- **Stored in full,** within the program's size limit. Queries are shared between the two response branches from the start, so the optimiser needs no QSVT pass.
- **Certificates** stay on the record, tied to the exact phases they cover. The bound on the **success sector** is reported beside the program's total ([ADR 0034](0034-approximation-evidence-is-separate-from-rewrite-claims.md)). The error there is at most the certified bound plus that total.
- **The target speeds up each piece.** A query goes to the native kernel registered for that exact body. A projector rotation becomes one pass over the amplitudes. All of it stays in one collective step ([ADR 0009](0009-prepared-sources-compose-under-one-collective-step.md)). It must make no more native calls than the halved schedule. Then the dedicated QSVT executor goes.
- **Combining encodings.** A weighted sum is a conjugation: preparation outside, one controlled call per term inside. Tensor products and Kronecker sums are stored structure too. State preparation stays a **streamed body**.
- **Pauli sums.** A **Pauli sum** gives a block encoding directly. Its scaling is exactly the sum of the absolute weights. The preparation angles are rounded, so its error is unknown until we have a checker for it.
- **No reference kernels.** `apply_reference` and `replay_reference` are removed everywhere. Tests replace them:
  - an encoding's gates are run at small sizes, and the block they encode is compared with the source matrix;
  - the native matching kernel is compared with the matching gate stream, in every amplitude;
  - the QSVT routine is compared with its two-branch definition, built from dense matrices in the test.
- **One solver backend.** The CFD solver's `scalar-reference` backend runs on those kernels, so it goes as well. QuEST becomes the only backend.

## Considered Options

- **Keep QSVT as a streamed body with calls inside.** Streamed bodies hold plain gates and passes do not open them ([ADR 0036](0036-a-streamed-body-is-checked-by-streaming-it-both-ways.md)), so the compiler would still see nothing.
- **Recognise a whole QSVT in the target.** Any rewrite could break the pattern, and the transform would drop to the slow path without warning. Each piece is recognised on its own instead.
- **A core operation for the projector rotation.** Every pass, backend and export would have to learn it. A conjugation with an `rz` inside says the same thing.
- **Let conjugations hold matrices that are unitary only to a tolerance.** With a matrix unitary to about 1e-6, controlling a degree 8 transform was wrong by about 1e-5.
- **Keep the reference kernels that do not replay their own gates.** Only the matching and sparse-access encodings have one. Any unitary circuit that encodes the right block is a correct encoding, so comparing the block is enough. The native matching kernel already gives a second implementation of the whole matching circuit.
- **Keep the kernels as a solver backend under another name.** Solving would still work without QuEST. It would also leave a second way to run QSVT that the compiler does not see.

## Consequences

- `scalar-reference` is the CFD solver's default today, and the only backend that works without QuEST. Solving will need the `quantum` feature and a QuEST installation. In the one recorded comparison it took 0.7 s and QuEST took 5.8 s, from single runs made at the same time.
- A stored transform takes about 1.6 kB per degree with today's operation type. The largest CFD polynomial on record, of degree 8,105, takes 13 MB. Degree 1,000,000 would take about 2 GB, and the limit refuses it unless raised.
- This lands after cost summaries, step 5 of [ADR 0033](0033-passes-work-on-sections-and-region-types-retire-last.md).
- The halved schedule's pull request uses the dense two-branch test and does not rewrite `apply_reference`.

Decided in [How does QSVT become structure the optimiser can rewrite?](https://github.com/eessmann/quest-rs/issues/122).
