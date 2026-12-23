# Amplitude recipes and coordinate observables are open, and their costs are declarations

quest-cfd's consumers read two kinds of value one entry at a time:
- an **amplitude recipe**, such as a lift's initial state;
- a **coordinate observable**, such as a readout.

Each declares what one read costs: retained bytes, query bytes and query work, plus selection work for an observable. Each also carries an identity derived from its data. A consumer takes the recipe itself and admits it on the call that receives it, so the costs it checks are the ones that recipe declares. Limits structs keep only budgets, never a caller's copy of a recipe's costs.

Both traits are open, and the costs are declarations that consumers trust, not measurements. A wrong declaration can only misbudget a classical query. The consumers still catch a recipe's errors and non-finite values, and reject them collectively. A recipe that panics while MPI is live aborts the job (ADR-0003). That is unlike a prepared source, whose execution envelope composes into a committed native effect (ADR-0009), so sealing these traits would buy little. Tests implement the traits to make deliberately bad recipes.

## Considered Options

- **Sealed traits with a test-support adapter,** as for prepared sources. Every bad-recipe test would need a library feature, and nothing unsafe depends on the declarations being honest.
- **A public closure adapter with declared costs.** It is convenient for ad-hoc callers, but callers could go back to copying costs by hand.
- **Measured costs.** Measuring retained bytes and query work per read would cost more than the classical queries they budget.
- **Caller-chosen identities.** These were the previous approach. Tests picked numbers like `7` and `719`, and agreement across ranks proved nothing about the data.

Decided in [Indexed scalar source: go/no-go and interface](https://github.com/eessmann/quest-rs/issues/19).
