# Prepared owners share retained memory and run identity, not execution cost

Every prepared owner shares two things:
- **A ledger of its retained memory.** Its entries are modeled for QuEST handles and measured for Rust capacities, which are reserved at an upper bound and then only shrunk.
- **A stamp checked by run admission.** It records the environment, the register shape and, for owners whose resources passed numerical admission, the numerical fingerprint.

Per-apply execution cost (work, native dispatches, MPI traffic and live peak bytes, checked against limits) is not shared. The matching owners keep their own execution envelopes behind the prepared source. The native-program owners (`PreparedRegion`, `PreparedProgram`) have no envelope.

Retained memory and run identity mean the same thing for every owner; only where the byte count comes from differs, and the two entry kinds capture that. Execution cost differs by family. The matching owners compose envelopes from source to composite, while the native-program owners model no work or traffic at all, so one envelope type for every owner would force ceremony on them.

## Considered Options

- **One preparation frame for every owner**: fingerprint, reservation, run admission and a ledger. The matching owners' per-apply dry-runs would sit beside the native pools behind one interface. That makes the module shallower, and it duplicates what the prepared source owns.
- **One execution envelope type for every owner**, joining retained memory and per-apply cost. The native-program owners would carry empty work and traffic fields.
- **No frame**, keeping the estimate and materialize walks in sync by hand. This was rejected because the "estimate ≥ actual" property would have nowhere to live.

## Consequences

A future review will see one ledger beside the matching family's execution envelope. That is intended. The matching owners share one envelope type, composed from source to composite, and it doesn't merge with the ledger.

Decided in [Preparation frame: go/no-go and responsibilities](https://github.com/eessmann/quest-rs/issues/16). The matching family's single envelope type was settled in [Prepared source: one native transform executor](https://github.com/eessmann/quest-rs/issues/12).
