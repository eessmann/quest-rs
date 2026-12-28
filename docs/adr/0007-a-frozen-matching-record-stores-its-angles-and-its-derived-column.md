# A frozen matching record stores its angles and its derived column

A frozen matching record keeps both its gate angles (θ and φ) and its column (cosine, sine and phase). The angles are the source of truth. The column is derived from them once, when the record is made, and is never recomputed: not on load, not on another rank, not on another machine. Gate replay reads the angles and the record digest reads the column. So each consumer sees exactly the bits the record was frozen with.

The record digest in the matching header covers only the column's seven words. The angles are bound to the column in two ways: when records are decoded, they must agree with it within 1e-12; on disk, each bucket's semantic SHA-256 covers them bit for bit.

## Considered Options

- **Store only the angles and derive the column on read.** `sin_cos` comes from the platform's libm. A reader on another machine could derive different bits from the producer's, so its digest and its native execution would no longer match the producer's.
- **Keep whichever half each producer computes first.** The distributed completion step and quest-cfd start from θ, while the per-colour bounds start from the cosine. That is two kinds of record behind one type.
- **Extend the record digest to cover the angles.** That changes every header digest and descriptor construction identity, so persisted files would need a new version and v2 files would be rejected (ADR-0001). The semantic SHA-256 already covers the angles on disk.

## Consequences

- A record is 24 bytes larger than a bare column. Every shard carries the angles used to generate gates.
- The 1e-12 agreement check runs only where records are decoded. A record built in memory is consistent by construction.
- The encoding descriptor is derived from the matching header. [ADR 0041](0041-prepare-gate-circuits-for-the-actual-deployment.md) also requires agreement on the admitted gate stream, which includes the actual angles. Decided in [Matching gate stream: one generator behind MatchingResource](https://github.com/eessmann/quest-rs/issues/13).

Decided in [Frozen matching record: one record and manifest in quest-qsvt](https://github.com/eessmann/quest-rs/issues/8).
