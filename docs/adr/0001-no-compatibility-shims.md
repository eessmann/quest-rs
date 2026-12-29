# No compatibility shims

We change an interface by breaking it and normally migrate every workspace consumer in the same change. We never leave compatibility shims, aliases, forwarding modules, legacy pipelines or legacy format decoders behind. A versioned format that changes gets a new version and rejects the old version. One path per concept keeps the semantics, certificates and resource accounting auditable, because parallel legacy paths drift.

On the [SSA migration map](0033-passes-work-on-sections-and-region-types-retire-last.md#temporary-breaks),
an explicit, tracked break may span issues and pull requests. Every
deferred capability must work again by the end of the map. The prohibition
on shims still applies.

Originally recorded in `docs/plans/2026-09-29-architecture-synthesis.md` and `docs/plans/2026-10-02-static-numerical-core.md`.
