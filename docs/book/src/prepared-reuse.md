# Reusing preparations in a parameter sweep

For repeated runs with the same binding, prepare once. Run the owner on
each compatible register, resetting its input state when you want
independent trials. For a new binding, build a new executable plan and
prepare a new owner. Choose how to store the gate decompositions.

| Workload | Local method | Coherent MPI method |
| --- | --- | --- |
| One plan or few common actions across bindings | `prepare` | `prepare_coherent` |
| Several plans sharing constant actions | `prepare_with_library` | `prepare_coherent_with_library` |

All four methods already deduplicate actions within an owner. Lending a
`GateRecipeLibrary` lets another preparation find those actions too.
Every occurrence still executes in order.

## Bind twice and run in reverse order

Run `cargo run --locked -p quest-rs --example prepared_reuse` from the
workspace root. A Hadamard creates a superposition, Rz rotates it, and
a dense numerical X exchanges the amplitudes. For angle θ the expected
amplitudes are exp(iθ/2)/√2 and exp(−iθ/2)/√2. Both probabilities are
one half, so inspect the phases to tell the bindings apart.

```rust,no_run
{{#include ../../../crates/quest/examples/prepared_reuse.rs}}
```

The first owner puts H and Rz(0.25) into the library. The second reuses
H and holds Rz(−0.5) privately because both slots are occupied.
Both owners prepare their own native X pair, even though the template
holds one matrix. Running the older owner still uses 0.25.

## Choose the library limits

`RecipeLimits::new(work, profiles, storage_bytes)` limits cumulative
growth work, distinct actions and heap bytes. Each insertion costs one
decomposition plus the number of index entries moved or copied.
The byte limit covers index capacity, immutable allocations and overlap
during index growth. The library keeps existing entries. A miss that
exceeds a limit falls back to a private decomposition, charged once per
distinct action in that owner. Plan for this fallback in the environment
budget. Allocation errors still fail preparation.

The lookup key contains the gate kind and the exact ordered binary64
parameter bits after binding and resolving adjoints. Signed zeros differ.
Different wires and control signs can use the same decomposition. Each
occurrence retains its ordered operands and lane. A runtime-dependent
operand is resolved when its instruction executes. Replay never consults
or populates the library.

## Read a preparation report

Call `preparation_report()` on either kind of owner. The report stays
fixed through replay.

| Field | What it counts |
| --- | --- |
| `static_gates` | Direct static lanes or finite gates, plus gates in each retained canonical oracle body once. Runtime operands are excluded. |
| `private_decompositions` | Distinct actions stored privately. Repeated uses of the same miss count once. |
| `shared_decompositions` | Distinct actions this owner obtained from the library, including new insertions. |
| `matrix_variants` | Distinct signed descriptors across direct and oracle uses. Each binds retained storage, numerical evidence and an ordered control profile. |
| `matrix_pairs` | Physical forward and adjoint handle pairs held by this owner. |
| `retained_bytes` | The owner's charge to this environment, including requests, private storage, native resources and reusable scratch. |

The local `prepared_static_gates()` counter covers direct static dispatch
records only. A nested leaf with Rz(0.375) and phase(0.125) adds two
static gates to the report however many times the leaf is called.
Preparation keeps both directions, so these two gates contribute four
distinct actions. A self-adjoint H contributes only one.

A validated dense non-diagonal unitary can use one pair under multiple
control profiles. QuEST receives their controls separately. General,
diagonal and scalar operators embed controls into their entries and need
separate pairs per profile. Separate storage or different evidence also
requires separate pairs. Each request must pass current shape and
tolerance checks. [Native V2](optimization.md#choosing-what-to-count)
charges each physical matrix payload once and dispatches at each use.

### Total the storage

Add the live owners' `retained_bytes` and each library's
`retained_bytes()` once. These amounts describe managed storage.
Register storage, transient admission work and process overhead require
separate headroom. An environment's `allocated_bytes()` already includes
its live owners. Library storage sits outside that budget.

For example, in a local three-qubit run with 64 distinct Ry angles,
a private owner held 189,660 bytes. A library-backed owner held 184,540
bytes and the library held 7,680 bytes. One owner plus the library cost
192,220 bytes, an extra 2,560 bytes. Two owners with identical actions
cost 376,760 bytes together with the library, saving 2,560 bytes against
379,320 bytes for two private owners. These figures depend on the build,
plan and available capacity. Measure preparation and replay separately
before choosing for speed.

## Lifetime and collective responsibilities

Lend the library exclusively for preparation. It contains pure Rust data
and can serve independent environments subject to the
[native lifetime rules](runtime.md#native-lifetime-and-numerical-policy).
A failed preparation releases the new owner's reservations and native
resources. Valid library entries may remain. Existing owners stay usable.

Each run checks the environment, register width, allowed kind and
numerical stamp before effects. Channels require density registers.
Reprepare after an incompatible policy change. Drop owners and registers
before the environment. Keeping the library alive until its users finish
simplifies accounting. Dropping it first frees its index. Count
`GateDecomposition::ALLOCATION_BYTES` once per distinct surviving
shared allocation until its last handle drops.

Under MPI, use the same ordered collective steps on every rank. Each
rank may keep different library entries and limits. Reports are per rank.
Before allocation, ranks must agree on the coherent semantics, outputs,
deployment constraints, numerical policy and native sharing schedule.
A local budget failure rejects preparation on every rank. Keep teardown
in the same order, finishing with the environment, communicator and MPI
runtime. The library remains local throughout.
