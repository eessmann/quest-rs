# Qubits are linear values and a register is one value

SSA holds classical values, but its gates act on qubit places ordered by one memory token, so every analysis has to work out qubit dependencies again. We make each qubit a linear value: a gate consumes it and returns its next version, and every value is used exactly once on every path. Dependencies then follow from the values. A throwaway prototype converted 174 programs, and the 169 it could run matched today's interpreter in amplitudes, outputs, seeded samples and failures.

## Decision

- **Linear qubits replace places.** The builders and OpenQASM keep places as syntax, and promotion turns them into values. A program that cannot be promoted is a compile error. It never falls back to places.
- **A register is one linear value.** Its type records which elements are out. Taking or putting back a known element is checked by type and cannot fail.
- **One checked take per operation for run-time indices.** It tests every bound, then that the qubits differ, and may be a **classical failure**. The matching put has no index and cannot fail. The check always runs. Leaving it out needs a separate proof and is a later optimisation.
- **Registers are whole at every block edge, call and return.** A linear value is never used outside the block that defines it, so every live register passes through every block, even one that does not touch it.
- **One order token** passes through measurements, resets and classical failures ([ADR 0027](0027-a-failed-run-leaves-the-register-indeterminate.md)). It also keeps seeded samples in order, so there is no separate sampling token. It never counts towards depth.
- **Qubits keep their slots.** A put returns each qubit to where it was taken from, and block edges and returns preserve positions. A swap is always a gate.

## Considered Options

- **Keep run-time-indexed registers as places and make the rest linear.** CUDA-Q does this. Using both forms for one register made it drop a gate, and two sets of rules would have to agree everywhere.
- **Send each element across blocks separately.** With 200 `if`s over 64 qubits this passes 38,400 values between blocks instead of 600. Dependency depth was the same in every program measured.
- **Take one element at a time, with a run-time record of what is out**, as HUGR does. An element could stay out across a loop or call, but the verifier could not see it, and the put could fail too.
- **Let later blocks use a value that passes through untouched.** This would remove most block arguments, but the verifier would have to follow every path instead of making one pass.
- **Let a pass relabel qubits instead of swapping them.** Every consumer would then have to track a permutation.

## Consequences

- Linear checks add about 6% to 10% to verification time on typical programs, and up to 13% on the large ones measured.
- A program that declares many qubits separately pays for it: 64 of them across 200 `if`s also gives 38,400 block arguments. Declaring a register avoids this.
- Holding a run-time-indexed qubit across a loop or call means putting it back and taking it again, with the check each time.
- The verifier needs its own rule for what can fail ([ADR 0002](0002-independent-verifiers-are-deliberate-duplication.md)). The prototype shared one with promotion.
- The prototype did not run oracles, numerical payloads or channels, did not convert finite regions, and did not test moving gates between blocks. The implementation must cover all of these.

Decided in [Can linear qubits carry branches, loops, registers and run-time indices?](https://github.com/eessmann/quest-rs/issues/115). Prototype: branch `prototype/linear-qubits`.
