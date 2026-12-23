# Persisted matching loader payload admission

The collective `load_matching` agrees on partition shape, every `PersistenceLimits` field, and an initial payload/work floor before opening the manifest. A small loader budget therefore rejects before incidental file IO. Source-dependent count/work admission and requested allocation checks remain.

The returned `LoadedMatching` has verified bucket byte/semantic hashes, coefficients, frozen rotation/phase consistency, cyclic ownership, unique source keys, global count/digest and a closed bijective permutation. The closure check routes every column to the owner of its destination and builds that owner's reverse directory. The directory is dropped once the check passes, so a loaded matching retains only its source-owned records, with no replicated global coefficient vector. It reaches native execution only through the consuming `into_prepared_matching`; it emits no gate stream.

`load_statistics()` exposes rank-local wall time for metadata/admission, reading/validation and reverse-directory construction, plus the exact logical broadcast count of that construction and actual local record lengths/capacities. Clones preserve immutable load observations. Timings include collective waiting and exclude caller idle time and native preparation. Logical broadcast counts exclude MPI-internal checks and are not measured network bytes.

The loader admits the following conservative simultaneous Rust payload envelope, with checked arithmetic:

```text
max_manifest_bytes + max_buffer_bytes
+ records.capacity() * sizeof(FrozenMatchingRecord)
+ reverse.capacity() * sizeof(ReverseRecord)
+ 16 KiB control/stack allowance + 4096 bytes bookkeeping
+ sizeof(Data) + sizeof(LoadedMatching)
+ sizeof(MatchingManifest) + sizeof(MatchingBucketInput)
+ 2 * sizeof(usize)
```

The fixed allowances are models, not measurements of compiler stack or allocator overhead. Both declared IO envelopes remain charged even when some temporary owners have dropped. The requested reverse size is used before that allocation; its actual capacity replaces that prediction immediately after reserve. Record capacity is agreed before bucket IO/fill/sort, and reverse capacity is agreed before the first reverse-directory broadcast. Failed local reserve/admission/IO stages agree before peers advance. Loading does not mutate a quantum register.

Adjacent IO guards reconcile manifest input capacity before resize/read. The bounded Serde visitor charges actual receipt-vector growth and String capacity before push/fill; it caches incremental charges rather than rescanning accumulated receipt owners. Manifest admission retains its existing `3 * input capacity + 8192 + sizeof(MatchingManifest)` scratch/error allowance, plus owned receipt/String payload. Typed chunk capacity is checked before dataset reads; actual returned disk-vector capacity is checked before conversion. The read-buffer envelope is `typed capacity * sizeof(FrozenMatchingRecord) + disk capacity * sizeof(DiskRecord) + 8192`; the integrity pass hashes raw rows and checks their order with no typed buffer, and the read pass decodes each row once with `FrozenMatchingRecord::from_words`. Existing schema, ASCII/escape, hash, ordering and file-size checks remain.

An allocator or native call can return a larger allocation before its actual capacity is inspectable. That temporary rejected allocation may exceed a modeled cap and is then dropped. These are downstream-work admission checks, not a hard allocator quota. HDF5 handles/caches, metadata discovery and returned header/owner metadata, filesystem/native/MPI internals, allocator overhead and process RSS are outside this Rust payload model. Disabling the raw-data chunk cache does not bound the HDF5 metadata cache. Use separate OS/process limits when those costs matter.

`LoadedMatching::retained_bytes()` reports conservative returned source accounting: the records, without the dropped reverse directory or the transient loader peak. A caller using a collective runtime reserves the declared loader envelope while loading, alongside existing register/child owners, then accounts the returned owner during [consuming native preparation](persisted-matching-preparation.md). An external reservation does not enforce an allocator quota. Aliases and native preparation have their own admission contract. Publication uses its separate producer/storage admission.

The approved persisted weighted consumer declares a 1 MiB loader cap and a matching 1 MiB external reservation, with 256 KiB manifest, 32 KiB chunk-buffer and 16-record chunk limits. Those declarations must actually admit the inputs; no automatic increase follows rejection. Native preparation retains its separate 4 MiB limit. No weighted consumer campaign is established by this loader correction.

Test-only real reserve inflation at one rank checks record/reverse rejection before bucket/routing work, unchanged register/accounting, and continued use of an already prepared child. Additional bounded subprocesses check manifest input, receipt, String, typed-chunk and disk-chunk capacity before downstream fill/conversion. The persisted load/restart and bridge matrices retain full unitary tests at 1/2/4/8 ranks and independent split groups. Historical bridge/checkpoint receipts keep their original source identities; this correction is a separate stage.
