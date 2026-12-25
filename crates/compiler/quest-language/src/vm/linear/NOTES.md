# PROTOTYPE: linear qubits. Throwaway, never merge.

Question: [can linear qubits carry branches, loops, registers and run-time indices?](https://github.com/eessmann/quest-rs/issues/115)

**Answer: yes.** Every program tried could be promoted, passed a separate verifier, and
behaved the same as today's interpreter.

## The form that worked

- A register is one linear value. Its type says which elements are out.
- **Known index:** take and put are checked by type alone and cannot fail.
- **Run-time index:** one take per operation covers all its run-time operands. It tests
  every bound, then that the qubits differ. The matching put has no index and cannot fail.
- A register is whole at every block edge, call and return.
- One order token sequences measurements, resets and classical failures.
- Every qubit returns to its own slot, so nothing is swapped silently.

`examples/` shows four programs in this form.

## What was checked

174 programs: 153 taken from this repository's tests, examples and docs, and 21 written
here for the awkward cases (`programs/`). 169 of them are small enough to run. Each was tried
before and after constant folding, in three promotion modes. Totals over all of those:

| Check | Result |
|---|---|
| Runs compared with today's interpreter | 5,184, of which 397 fail on purpose |
| Amplitudes, outputs, seeded samples, failure cause and place | all equal; largest amplitude difference 8e-16 |
| Random instruction orders the form allows | 31,104, all equivalent |
| The same, ignoring the order token | 1,186 of 31,104 changed the outcome |
| Programs broken in nine ways | 29,378 made, 29,302 refused, 76 harmless, 0 missed |

## What was measured

- **Precision.** Dependency depth is never worse than `QuantumFlow`, and better for 8 of 174
  programs. (One gate with no qubits counts here and is skipped there.) On 5,000 random gates over a 64-qubit register: 5,000 layers from today's
  block graph, 334 from `QuantumFlow` and from this form.
- **Verifier.** One pass, on top of today's verifier. It adds 6% to 10% on the two corpora
  and about 1% to 13% on the large programs when registers stay whole. Sending elements separately
  raises the worst case to about 35%.
- **Block arguments.** With 200 `if`s over a 64-qubit register: 600 when the register stays
  whole at block edges, 38,400 when its elements travel separately. The depth is the
  same. 64 separately declared qubits cost 38,400 either way, and 98% of those only pass through.
- **Run-time indices.** The repository's programs use 6, against 419 constant or whole-register
  uses, and all 6 are program inputs. In the written programs, simple range reasoning showed
  15 of 27 run-time takes safe. The rest depend on inputs or on facts it does not track.
- **Holding a run-time qubit across a block.** Only the two programs written to do it did.
  Each retake repeats the check.

## Not covered

- Oracles, numerical payloads and channels were not run. Finite `QuantumRegion` circuits
  were not converted.
- Reordering was tested inside blocks, not across them.
- The verifier shares its "can this fail?" rule with promotion. A real one needs its own.
- Timings are of prototype code on one shared machine.

## Run it

    cargo run --release -p quest-compile --example linear_prototype -- <folder of .qasm> <output folder>

`harvest.py <folder>` collects the repository's programs. Hundreds of candidates do not compile on
their own, because tests include invalid programs and templates; those are skipped.
