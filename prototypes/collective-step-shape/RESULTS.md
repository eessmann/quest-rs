# Collective step shapes: scenario results

4 simulated ranks. "agreements" counts fixed-size reductions this rank joined in the operation (teardown excluded).

## state_vector: happy path

Handshake, `count` equality and admission ride on one agreement (today: `begin` ≈ 8 rounds + 1).

| shape | rank | agreements | outcome |
|---|---|---|---|
| A scoped | 0 | 1 | Ok |
| A scoped | 1 | 1 | Ok |
| A scoped | 2 | 1 | Ok |
| A scoped | 3 | 1 | Ok |
| B session | 0 | 1 | Ok |
| B session | 1 | 1 | Ok |
| B session | 2 | 1 | Ok |
| B session | 3 | 1 | Ok |
| C builder | 0 | 1 | Ok |
| C builder | 1 | 1 | Ok |
| C builder | 2 | 1 | Ok |
| C builder | 3 | 1 | Ok |

## P1 · one rank's admission fails (state_vector)

Rank 2's budget is 64 bytes; a 3-qubit register needs 128.

| shape | rank | agreements | outcome |
|---|---|---|---|
| A scoped | 0 | 1 | Err: StateVector #0 rejected by another rank |
| A scoped | 1 | 1 | Err: StateVector #0 rejected by another rank |
| A scoped | 2 | 1 | Err: memory budget exceeded: requested 128, available 64 |
| A scoped | 3 | 1 | Err: StateVector #0 rejected by another rank |
| B session | 0 | 1 | Err: StateVector #0 rejected by another rank |
| B session | 1 | 1 | Err: StateVector #0 rejected by another rank |
| B session | 2 | 1 | Err: memory budget exceeded: requested 128, available 64 |
| B session | 3 | 1 | Err: StateVector #0 rejected by another rank |
| C builder | 0 | 1 | Err: StateVector #0 rejected by another rank |
| C builder | 1 | 1 | Err: StateVector #0 rejected by another rank |
| C builder | 2 | 1 | Err: memory budget exceeded: requested 128, available 64 |
| C builder | 3 | 1 | Err: StateVector #0 rejected by another rank |

## P9 · common arguments differ (state_vector)

Rank 1 asks for 4 qubits, the others for 3.

| shape | rank | agreements | outcome |
|---|---|---|---|
| A scoped | 0 | 1 | Err: StateVector #0 rejected: common inputs differ between ranks |
| A scoped | 1 | 1 | Err: StateVector #0 rejected: common inputs differ between ranks |
| A scoped | 2 | 1 | Err: StateVector #0 rejected: common inputs differ between ranks |
| A scoped | 3 | 1 | Err: StateVector #0 rejected: common inputs differ between ranks |
| B session | 0 | 1 | Err: StateVector #0 rejected: common inputs differ between ranks |
| B session | 1 | 1 | Err: StateVector #0 rejected: common inputs differ between ranks |
| B session | 2 | 1 | Err: StateVector #0 rejected: common inputs differ between ranks |
| B session | 3 | 1 | Err: StateVector #0 rejected: common inputs differ between ranks |
| C builder | 0 | 1 | Err: StateVector #0 rejected: common inputs differ between ranks |
| C builder | 1 | 1 | Err: StateVector #0 rejected: common inputs differ between ranks |
| C builder | 2 | 1 | Err: StateVector #0 rejected: common inputs differ between ranks |
| C builder | 3 | 1 | Err: StateVector #0 rejected: common inputs differ between ranks |

## P3 · operation mismatch at the handshake

Rank 3 calls `prepare` while the others call `state_vector`. Same engine in every shape, so shown once.

| shape | rank | agreements | outcome |
|---|---|---|---|
| A scoped | 0 | 1 | ✖ ended by job abort |
| A scoped | 1 | 1 | ✖ ended by job abort |
| A scoped | 2 | 1 | ✖ ended by job abort |
| A scoped | 3 | 1 | ✖ ended by job abort |
| A scoped | log | | `rank 3: job abort in Prepare #0: handshake mismatch: this rank is in Prepare #0 phase 0, another in StateVector #0 phase 0` |
| A scoped | log | | `rank 0: job abort in StateVector #0: handshake mismatch: this rank is in StateVector #0 phase 0, another in Prepare #0 phase 0` |
| A scoped | log | | `rank 1: job abort in StateVector #0: handshake mismatch: this rank is in StateVector #0 phase 0, another in Prepare #0 phase 0` |

## P4 · native failure after the commit point (state_vector)

QuEST's allocation fails on rank 0 after the collective allocation.

| shape | rank | agreements | outcome |
|---|---|---|---|
| A scoped | 0 | 1 | ✖ ended by job abort |
| A scoped | 1 | 1 | ✖ ended by job abort |
| A scoped | 2 | 1 | ✖ ended by job abort |
| A scoped | 3 | 1 | ✖ ended by job abort |
| A scoped | log | | `rank 0: job abort in StateVector #0: failure after the commit point: QuEST failed: createQureg` |
| B session | 0 | 1 | ✖ ended by job abort |
| B session | 1 | 1 | ✖ ended by job abort |
| B session | 2 | 1 | ✖ ended by job abort |
| B session | 3 | 1 | ✖ ended by job abort |
| B session | log | | `rank 0: job abort in StateVector #0: failure after the commit point: QuEST failed: createQureg` |
| C builder | 0 | 1 | ✖ ended by job abort |
| C builder | 1 | 1 | ✖ ended by job abort |
| C builder | 2 | 1 | ✖ ended by job abort |
| C builder | 3 | 1 | ✖ ended by job abort |
| C builder | log | | `rank 0: job abort in StateVector #0: failure after the commit point: QuEST failed: createQureg` |

## P10 · after a rejection, the next step succeeds

Rank 2's budget is 64 bytes: 3 qubits are rejected, then 2 qubits (64 bytes) succeed.

| shape | rank | agreements | outcome |
|---|---|---|---|
| A scoped | 0 | 2 | Err: StateVector #0 rejected by another rank → Ok |
| A scoped | 1 | 2 | Err: StateVector #0 rejected by another rank → Ok |
| A scoped | 2 | 2 | Err: memory budget exceeded: requested 128, available 64 → Ok |
| A scoped | 3 | 2 | Err: StateVector #0 rejected by another rank → Ok |
| B session | 0 | 2 | Err: StateVector #0 rejected by another rank → Ok |
| B session | 1 | 2 | Err: StateVector #0 rejected by another rank → Ok |
| B session | 2 | 2 | Err: memory budget exceeded: requested 128, available 64 → Ok |
| B session | 3 | 2 | Err: StateVector #0 rejected by another rank → Ok |
| C builder | 0 | 2 | Err: StateVector #0 rejected by another rank → Ok |
| C builder | 1 | 2 | Err: StateVector #0 rejected by another rank → Ok |
| C builder | 2 | 2 | Err: memory budget exceeded: requested 128, available 64 → Ok |
| C builder | 3 | 2 | Err: StateVector #0 rejected by another rank → Ok |

## prepare: happy path

Today: `begin` + 10 `agree_result` + 2 `equal`. Here every check before `materialize` is local, so one agreement.

| shape | rank | agreements | outcome |
|---|---|---|---|
| A scoped | 0 | 1 | Ok |
| A scoped | 1 | 1 | Ok |
| A scoped | 2 | 1 | Ok |
| A scoped | 3 | 1 | Ok |
| B session | 0 | 1 | Ok |
| B session | 1 | 1 | Ok |
| B session | 2 | 1 | Ok |
| B session | 3 | 1 | Ok |
| C builder | 0 | 1 | Ok |
| C builder | 1 | 1 | Ok |
| C builder | 2 | 1 | Ok |
| C builder | 3 | 1 | Ok |

## P9 · payloads differ (prepare)

Rank 1 encodes a different plan payload.

| shape | rank | agreements | outcome |
|---|---|---|---|
| A scoped | 0 | 1 | Err: Prepare #0 rejected: common inputs differ between ranks |
| A scoped | 1 | 1 | Err: Prepare #0 rejected: common inputs differ between ranks |
| A scoped | 2 | 1 | Err: Prepare #0 rejected: common inputs differ between ranks |
| A scoped | 3 | 1 | Err: Prepare #0 rejected: common inputs differ between ranks |
| B session | 0 | 1 | Err: Prepare #0 rejected: common inputs differ between ranks |
| B session | 1 | 1 | Err: Prepare #0 rejected: common inputs differ between ranks |
| B session | 2 | 1 | Err: Prepare #0 rejected: common inputs differ between ranks |
| B session | 3 | 1 | Err: Prepare #0 rejected: common inputs differ between ranks |
| C builder | 0 | 1 | Err: Prepare #0 rejected: common inputs differ between ranks |
| C builder | 1 | 1 | Err: Prepare #0 rejected: common inputs differ between ranks |
| C builder | 2 | 1 | Err: Prepare #0 rejected: common inputs differ between ranks |
| C builder | 3 | 1 | Err: Prepare #0 rejected: common inputs differ between ranks |

## matching-LCU preparation: happy path

Two phases: the CPU constructor, then a node check on the maximum peak. Today ≈ 100 + 12·ranks + 8·compiled events rounds.

| shape | rank | agreements | outcome |
|---|---|---|---|
| A scoped | 0 | 2 | Ok |
| A scoped | 1 | 2 | Ok |
| A scoped | 2 | 2 | Ok |
| A scoped | 3 | 2 | Ok |
| B session | 0 | 2 | Ok |
| B session | 1 | 2 | Ok |
| B session | 2 | 2 | Ok |
| B session | 3 | 2 | Ok |
| C builder | 0 | 2 | Ok |
| C builder | 1 | 2 | Ok |
| C builder | 2 | 2 | Ok |
| C builder | 3 | 2 | Ok |

## Common rejection in phase 2 (matching LCU)

Rank 3's peak is 40 MiB; with 2 ranks per node that exceeds the 64 MiB node budget. Every rank sees the same maximum, so every rank fails the same local check and keeps the same cause.

| shape | rank | agreements | outcome |
|---|---|---|---|
| A scoped | 0 | 2 | Err: memory budget exceeded: requested 83886080, available 67108864 |
| A scoped | 1 | 2 | Err: memory budget exceeded: requested 83886080, available 67108864 |
| A scoped | 2 | 2 | Err: memory budget exceeded: requested 83886080, available 67108864 |
| A scoped | 3 | 2 | Err: memory budget exceeded: requested 83886080, available 67108864 |
| B session | 0 | 2 | Err: memory budget exceeded: requested 83886080, available 67108864 |
| B session | 1 | 2 | Err: memory budget exceeded: requested 83886080, available 67108864 |
| B session | 2 | 2 | Err: memory budget exceeded: requested 83886080, available 67108864 |
| B session | 3 | 2 | Err: memory budget exceeded: requested 83886080, available 67108864 |
| C builder | 0 | 2 | Err: memory budget exceeded: requested 83886080, available 67108864 |
| C builder | 1 | 2 | Err: memory budget exceeded: requested 83886080, available 67108864 |
| C builder | 2 | 2 | Err: memory budget exceeded: requested 83886080, available 67108864 |
| C builder | 3 | 2 | Err: memory budget exceeded: requested 83886080, available 67108864 |

## P2 / issue #2 · a local `?` after an agreement (matching LCU)

Rank 1 fails locally in phase 2, while its peers head for the last agreement. A: the step casts rank 1's "no" vote. B: the session's destructor does. C: the failing code can only sit inside a phase closure, so A's mechanism applies.

| shape | rank | agreements | outcome |
|---|---|---|---|
| A scoped | 0 | 2 | Err: PrepareMatchingLcu #0 rejected by another rank |
| A scoped | 1 | 2 | Err: invalid value: injected local failure between phases |
| A scoped | 2 | 2 | Err: PrepareMatchingLcu #0 rejected by another rank |
| A scoped | 3 | 2 | Err: PrepareMatchingLcu #0 rejected by another rank |
| B session | 0 | 2 | Err: PrepareMatchingLcu #0 rejected by another rank |
| B session | 1 | 2 | Err: invalid value: injected local failure between phases |
| B session | 2 | 2 | Err: PrepareMatchingLcu #0 rejected by another rank |
| B session | 3 | 2 | Err: PrepareMatchingLcu #0 rejected by another rank |
| C builder | 0 | 2 | Err: PrepareMatchingLcu #0 rejected by another rank |
| C builder | 1 | 2 | Err: invalid value: injected local failure between phases |
| C builder | 2 | 2 | Err: PrepareMatchingLcu #0 rejected by another rank |
| C builder | 3 | 2 | Err: PrepareMatchingLcu #0 rejected by another rank |

## B leaks its session (`mem::forget`)

Rank 1 forgets its open session in phase 2. Nothing casts its vote: its peers wait in the last agreement until rank 1 reaches its next step (here teardown), which finds the session still open and aborts.

| shape | rank | agreements | outcome |
|---|---|---|---|
| B session | 0 | 2 | ✖ ended by job abort |
| B session | 1 | 1 | ✖ ended by job abort |
| B session | 2 | 2 | ✖ ended by job abort |
| B session | 3 | 2 | ✖ ended by job abort |
| B session | log | | `rank 1: job abort in Teardown #1: a step was opened while another step's admission is still open` |

## project: a `&mut self` call site

Admission reads the register, the effect mutates it. C needs the `&mut` threaded through admission's return (the naive form is a `compile_fail` doctest).

| shape | rank | agreements | outcome |
|---|---|---|---|
| A scoped | 0 | 2 | Ok |
| A scoped | 1 | 2 | Ok |
| A scoped | 2 | 2 | Ok |
| A scoped | 3 | 2 | Ok |
| B session | 0 | 2 | Ok |
| B session | 1 | 2 | Ok |
| B session | 2 | 2 | Ok |
| B session | 3 | 2 | Ok |
| C builder | 0 | 2 | Ok |
| C builder | 1 | 2 | Ok |
| C builder | 2 | 2 | Ok |
| C builder | 3 | 2 | Ok |
