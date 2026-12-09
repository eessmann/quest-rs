# No compatibility shims: breaking changes migrate every consumer

We change an interface by breaking it and migrating every workspace consumer in the same change. We never leave compatibility shims, aliases, forwarding modules, legacy pipelines or legacy format decoders behind. A versioned format that changes gets a new version, and the old version is rejected rather than decoded. One path per concept keeps the semantics, certificates and resource accounting auditable, because parallel legacy paths drift. The cost is that an interface change cannot land half-done.

Originally recorded in `docs/plans/2026-09-29-architecture-synthesis.md` and `docs/plans/2026-10-02-static-numerical-core.md`.
