# Prepared owners walk their plan once into ledger requests

A prepared owner that holds native resources (`PreparedRegion`, `PreparedProgram`) walks its plan once. At each step of the walk it requests what it needs from its ledger. The ledger deduplicates and returns a typed id at once, and the owner builds its prepared op with that id in place. Preparation admission is then a pure function of those requests and the inputs the caller read from the environment. Materialization only allocates native handles, in id order. We chose one walk for two reasons: the estimate and the materialization read the same requests, so they cannot drift apart, and native allocation is the only thing left for after a collective commit point.

So the walk allocates the owner's Rust ops while admission is still deciding. Each request and each op is charged against the available budget before it is allocated. "Admission precedes allocation" therefore still holds for every allocation, and no native resource is allocated before admission completes.

## Considered Options

- **One walk, run twice through a ledger seam**: once with an estimating adapter, then again with a materializing adapter. Having two adapters makes the seam real, but they exist only to repeat one walk.
  - Each owner's walk must be a trait impl, because a closure cannot be generic over the ledger.
  - The kinds would be open, so the handle pools would be type-erased and downcast on every dispatch.
  - The second walk runs after a collective commit point, where any non-native failure, such as an index conversion, aborts the job.
- **One shell per owner** (`Prepared<Ops>`) that walks, admits, reserves and stamps in one call. It is deeper per owner, but only two owners use the ledger. It also moves the reservation away from the caller and puts the stamp behind the shell. The matching owners, which use only measured entries and a shape stamp, could not use it.

## Consequences

- **The resource kinds are closed:** matrix variant, Kraus channel, reset map, oracle bodies, scratch and fixed. Oracle bodies request their matrix variants at admission, once every control profile is known.
- **The stamp's register kind comes from the ledger.** A density matrix is required exactly when a Kraus channel was requested.
- **A `PreparedRegion`'s zeroed bits become retained scratch in its ledger**, so run admission returns only a run token.

Decided in [Preparation ledger and stamp: interface sketch against real call sites](https://github.com/eessmann/quest-rs/issues/24). Prototype: branch `prototype/preparation-shape`.
