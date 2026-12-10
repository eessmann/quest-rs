# Prepared owners share retained memory and run identity, not execution cost

Every prepared owner shares two things:
- **A ledger of its retained memory.** Its entries are modeled for QuEST handles and measured for Rust capacities, which are reserved at an upper bound and then only shrunk.
- **A stamp checked by run admission.** It records the environment, the register shape and, for owners whose resources passed numerical admission, the numerical fingerprint.

Per-apply execution cost (work, native dispatches, MPI traffic and live peak bytes, checked against limits) is not shared. The matching owners keep their own cost receipts behind the prepared source. The native-program owners (`PreparedRegion`, `PreparedProgram`) have no such receipt.

Retained memory and run identity mean the same thing for every owner; only where the byte count comes from differs, and the two entry kinds capture that. Execution cost differs by family. The matching owners compose receipts from child to parent, while the native-program owners model no work or traffic at all, so one receipt type would force ceremony on them.

## Considered Options

- **One preparation frame for every owner**: fingerprint, reservation, run admission and a ledger. The matching owners' per-apply dry-runs would sit beside the native pools behind one interface. That makes the module shallower, and it duplicates what the prepared source owns.
- **One cost receipt type for every owner**, joining retained memory and per-apply cost. The native-program owners would carry empty work and traffic fields.
- **No frame**, keeping the estimate and materialize walks in sync by hand. This was rejected because the "estimate ≥ actual" property would have nowhere to live.

## Consequences

A future review will see one ledger beside several per-family cost receipts. That is intended. The receipts may share a core within the matching family; they don't merge with the ledger.

Decided in [Preparation frame: go/no-go and responsibilities](https://github.com/eessmann/quest-rs/issues/16).
