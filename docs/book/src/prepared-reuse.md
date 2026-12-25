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
`quest::preparation::GateRecipeLibrary` lets another preparation find those actions too.
Every occurrence still executes in order.

## Bind twice and run in reverse order

Run `cargo run --locked -p quest-rs --example prepared_reuse` from the
workspace root. A Hadamard creates a superposition, Rz rotates it, and
a dense numerical X exchanges the amplitudes. For angle θ the expected
amplitudes are exp(iθ/2)/√2 and exp(−iθ/2)/√2. Both probabilities are
one half, so inspect the phases to tell the bindings apart.

```rust,no_run
{{#include ../../../crates/runtime/quest/examples/prepared_reuse.rs}}
```

The first owner puts H and Rz(0.25) into the library. The second reuses
H and holds Rz(−0.5) privately because both slots are occupied.
Both owners prepare their own native X pair, even though the template
holds one matrix. Running the older owner still uses 0.25.

## Choose the library limits

`RecipeLimits::new(work, profiles, storage_bytes)` limits cumulative
growth work, distinct actions and heap bytes. Each insertion costs one
decomposition plus the number of index entries moved or copied.
The byte limit covers the live byte counter, index capacity, immutable
decompositions and the overlap of old and new index buffers during
growth. An empty library allocates nothing. A full library keeps its
existing entries. A miss that exceeds a limit falls back to a private
decomposition, charged once per distinct action in that owner. Plan for
this fallback in the environment budget. Allocation errors still fail
preparation.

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
| `retained_bytes` | The owner's charge to this environment, including dispatch records, private storage, modeled native resources and reusable scratch. |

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

Allow extra room during preparation. The signed descriptors, control
states and native pairs stay with the owner. The lookup indexes, pair
requests and embedded control profiles drop once the transfers are
ready. The forward and adjoint upload buffers stay charged through
native allocation. The report excludes both groups of temporary
allocations.

### Total the storage

Add the live owners' `retained_bytes` and each library's
`retained_bytes()` once. An environment's `allocated_bytes()` already
includes its owners. Library storage sits outside that budget. Allow
separate headroom for registers, temporary allocations and process
overhead.

If you may drop the library first, save the result of `library.storage()`
as `storage` after preparation. An empty library returns `None`.
Otherwise you get a read-only `GateRecipeStorage` observer. Use
`storage.as_ref().map_or(0, |s| s.retained_bytes())` for that library's
contribution to the total. Clones read the same counter. Count it once.

Dropping the library releases its index and every unused decomposition.
Each shared action stays charged until its last user drops. Suppose you
drop the library before either owner in the example above. Both H and
Rz(0.25) survive. If you then drop the first owner, Rz(0.25) is freed
while the second owner still uses H. Once both owners have dropped,
the observer reports just its own counter,
`GateRecipeStorage::ALLOCATION_BYTES`. Dropping the final observer
then releases those bytes.

In a local three-qubit run with 64 distinct Ry angles, a private owner
held 190,172 bytes. A library-backed owner held 184,540 bytes and the
library held 8,216 bytes. One owner plus the library cost 192,756
bytes, an extra 2,584 bytes. Two simultaneous owners using the same
actions cost 377,296 bytes together with the library, saving 3,048 bytes
against 380,344 bytes for two private owners. These figures depend on
the build, plan and index capacity. Measure preparation and replay
separately before choosing for speed.

## Lifetime and collective responsibilities

Lend the library exclusively for preparation. It contains pure Rust
data and carries no environment, native handles or numerical approval.
Each preparation checks its own available memory and numerical policy.
The example uses two simultaneous owners in one environment. QuEST
[allows native initialization only once per process](runtime.md#native-lifetime-and-numerical-policy),
even after teardown. Different processes each need their own library.

A failed preparation releases the new owner's reservations and native
resources. Valid library entries may remain. Existing owners stay usable.
Each run checks the environment, register width, allowed kind and
numerical stamp before effects. Channels require density registers.
Reprepare after an incompatible policy change. Drop owners and registers
before the environment.

Under MPI, use the same ordered collective steps on every rank. Each
rank may keep different library entries and limits. Reports are per rank.
Before allocation, ranks must agree on the coherent semantics, outputs,
deployment constraints, numerical policy and native sharing schedule.
A local budget failure rejects preparation on every rank. Keep teardown
in the same order, finishing with the environment, communicator and MPI
runtime. The library remains local throughout.
